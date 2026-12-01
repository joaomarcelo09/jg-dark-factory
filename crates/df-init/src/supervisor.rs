//! The supervisor: starts, owns, reaps and restarts every agent process in the lab.
//!
//! Live sessions (Orchestrator, Coordinators) are one process each, driven through the harness
//! adapter's [`LiveProtocol`]. `df-init` delivers every message itself, one at a time, and
//! acknowledges it once the turn that handled it has ended. Workers are one-shot processes; their
//! result is mailed to the agent that started them.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use df_core::fsutil::OwnerLog;
use df_core::roles::{HarnessId, Role, RolesConfig, SlotKind};
use df_core::settings::LabSettings;
use df_core::status::AgentState;
use df_harness::{
    LabProfile, Launch, LiveEvent, LiveProtocol, Model, SessionStart, TurnResult, adapter,
};
use df_hub::mail::Kind;
use df_hub::proto::{HubReply, HubRequest};
use df_memory::{Caller, Memory, NewEntry, Scope, Source};
use serde_json::json;

use crate::table::{AgentRecord, AgentTable};

/// Where things are inside the container. Overridable for tests.
#[derive(Debug, Clone)]
pub struct InitPaths {
    pub lab: PathBuf,
    pub hub_socket: PathBuf,
    pub harness_dir: PathBuf,
    pub login_dir: PathBuf,
    pub profile_dir: PathBuf,
}

impl Default for InitPaths {
    fn default() -> Self {
        InitPaths {
            lab: "/lab".into(),
            hub_socket: df_core::paths::inside::HUB_SOCKET.into(),
            harness_dir: df_core::paths::inside::HARNESS_BIN.into(),
            login_dir: "/opt/df/login".into(),
            profile_dir: df_core::paths::inside::PROFILE.into(),
        }
    }
}

impl InitPaths {
    pub fn agents_json(&self) -> PathBuf {
        self.lab.join("state/agents.json")
    }
    pub fn homes(&self) -> PathBuf {
        self.lab.join("home")
    }
    pub fn memory_db(&self) -> PathBuf {
        self.lab.join("memory/memory.db")
    }
    pub fn agent_dir(&self, agent: &str) -> PathBuf {
        self.homes().join(agent).join(".df")
    }
    pub fn harness_binary(&self, h: HarnessId) -> PathBuf {
        self.harness_dir
            .join(h.as_str())
            .join(adapter(h).binary_name())
    }
}

/// One message to deliver into a live session.
#[derive(Debug, Clone, PartialEq)]
struct Delivery {
    mail_id: Option<String>,
    from: String,
    text: String,
    internal: Option<Internal>,
    /// Turns that crashed on this message so far.
    attempts: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Internal {
    Brief,
    HandoverRequest,
    HandoverSeed,
}

/// One slot ask's outcome: granted, a place in the hub's FIFO queue, or a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SlotOutcome {
    Granted,
    Queued { position: u32 },
    Refused(String),
}

/// A start waiting for a hub slot: a live session, or a worker's one-shot job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingStart {
    Live,
    Worker,
}

/// How long a queued start sleeps between slot re-asks: well under the hub's ~60 s stale drop,
/// so a waiting ask keeps its place. Tests shrink it.
static SLOT_POLL_MS: AtomicU64 = AtomicU64::new(5_000);

fn slot_poll() -> Duration {
    Duration::from_millis(SLOT_POLL_MS.load(Ordering::Relaxed))
}

struct Runtime {
    generation: u64,
    pid: i32,
    stdin: Option<ChildStdin>,
    proto: Option<Box<dyn LiveProtocol>>,
    queue: VecDeque<Delivery>,
    current: Option<Delivery>,
    last_event: Instant,
    expected_exit: bool,
    /// Text streamed during the current turn (fallback for harnesses whose result lacks it).
    streamed: String,
    started: Instant,
    resumed: bool,
}

struct State {
    table: AgentTable,
    run: BTreeMap<String, Runtime>,
    settings: LabSettings,
    roles: RolesConfig,
    profile: LabProfile,
    stopping: bool,
    generation: u64,
    dirty: bool,
    seen_mail: BTreeMap<String, Vec<String>>,
    /// Agents waiting in backoff: name -> when to restart.
    backoff: BTreeMap<String, (Instant, Duration)>,
    /// Messages for running workers, run as a fresh follow-up job when the worker finishes.
    followups: BTreeMap<String, Vec<(String, String)>>,
    /// Workers stopped on request, until their run ends: name -> who stopped them.
    stopped_by: BTreeMap<String, String>,
    /// Starts waiting for a hub slot: name -> the wait thread that owns the wait.
    waiting: BTreeMap<String, u64>,
    /// The id of the next wait thread.
    wait_seq: u64,
}

pub struct Supervisor {
    st: Mutex<State>,
    pub paths: InitPaths,
    log: OwnerLog,
}

fn now_s() -> String {
    Utc::now().to_rfc3339()
}

fn hub(paths: &InitPaths, req: &HubRequest) -> HubReply {
    df_hub::proto::call(&paths.hub_socket, req)
        .unwrap_or_else(|e| HubReply::err(format!("hub unreachable: {e}")))
}

impl Supervisor {
    pub fn new(paths: InitPaths) -> Arc<Supervisor> {
        let table = AgentTable::load(&paths.agents_json());
        let settings =
            serde_json::from_value(hub(&paths, &HubRequest::Settings).data).unwrap_or_default();
        let roles =
            serde_json::from_value(hub(&paths, &HubRequest::Roles).data).unwrap_or_default();
        let profile =
            LabProfile::load(&paths.profile_dir).unwrap_or_else(|_| LabProfile::builtin());
        let log = OwnerLog::new(paths.lab.join("run/init.log"));
        Arc::new(Supervisor {
            st: Mutex::new(State {
                table,
                run: BTreeMap::new(),
                settings,
                roles,
                profile,
                stopping: false,
                generation: 0,
                dirty: true,
                seen_mail: BTreeMap::new(),
                backoff: BTreeMap::new(),
                followups: BTreeMap::new(),
                stopped_by: BTreeMap::new(),
                waiting: BTreeMap::new(),
                wait_seq: 0,
            }),
            paths,
            log,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn note(&self, msg: &str) {
        let _ = self.log.append(msg);
        eprintln!("df-init: {}", df_core::redact::redact(msg));
    }

    /// The harness's model list, from the host's shared cache (`refresh` bypasses its TTL).
    /// `None` when the host cannot answer: no launch may be blocked on it.
    fn harness_models(&self, h: HarnessId, refresh: bool) -> Option<Vec<Model>> {
        let reply = hub(
            &self.paths,
            &HubRequest::Models {
                harness: h.as_str().into(),
                refresh,
            },
        );
        if !reply.ok {
            return None;
        }
        serde_json::from_value(reply.data).ok()
    }

    /// Checks an agent's model and effort against the harness's model list before a launch: a
    /// model the harness no longer offers falls back to the harness default, an effort that model
    /// does not offer is dropped up front. The user is told, since the pair comes from their
    /// Settings. Without a list nothing changes: a launch is never blocked on it.
    fn validate_model(&self, name: &str, rec: AgentRecord) -> AgentRecord {
        let mut rec = rec;
        let Some(list) = self.harness_models(rec.harness, false) else {
            return rec;
        };
        let (model, effort) =
            validate_launch(rec.harness, rec.model.clone(), rec.effort.clone(), &list);
        if model == rec.model && effort == rec.effort {
            return rec;
        }
        let mut why = Vec::new();
        if model != rec.model {
            why.push(format!(
                "{} is not offered by {}; it starts on {model} instead",
                rec.model, rec.harness
            ));
        }
        if let Some(e) = &rec.effort
            && effort.is_none()
        {
            why.push(format!(
                "{model} has no `{e}` effort level; it starts at the model's default effort"
            ));
        }
        let notice = format!("{name} ({}): {}", rec.role, why.join("; "));
        self.note(&notice);
        let _ = hub(
            &self.paths,
            &HubRequest::MailSend {
                from: "lab".into(),
                to: "user".into(),
                body: format!(
                    "{notice}. Pick a model and effort the harness offers in Settings to avoid \
                     this."
                ),
                kind: Kind::Report,
                reply_to: None,
            },
        );
        let _ = hub(
            &self.paths,
            &HubRequest::Audit {
                actor: "df-init".into(),
                action: "model_fallback".into(),
                detail: json!({
                    "agent": name,
                    "harness": rec.harness.as_str(),
                    "model": rec.model,
                    "effort": rec.effort,
                    "launched_model": model,
                    "launched_effort": effort,
                }),
            },
        );
        {
            let mut st = self.lock();
            if let Some(r) = st.table.agents.get_mut(name) {
                r.model = model.clone();
                r.effort = effort.clone();
            }
            st.dirty = true;
        }
        rec.model = model;
        rec.effort = effort;
        rec
    }

    /// Re-reads role settings and the profile from the host (read at the moment of use).
    fn refresh_settings(&self) {
        let settings: Option<LabSettings> =
            serde_json::from_value(hub(&self.paths, &HubRequest::Settings).data).ok();
        let roles: Option<RolesConfig> =
            serde_json::from_value(hub(&self.paths, &HubRequest::Roles).data).ok();
        let profile = LabProfile::load(&self.paths.profile_dir).ok();
        let mut st = self.lock();
        if let Some(s) = settings {
            st.settings = s;
        }
        if let Some(r) = roles {
            st.roles = r;
        }
        if let Some(p) = profile {
            st.profile = p;
        }
    }

    fn transcript(&self, agent: &str, line: &str) {
        let _ = OwnerLog::new(self.paths.agent_dir(agent).join("transcript.log")).append(line);
    }

    fn publish(&self) {
        let agents: Vec<_> = {
            let mut st = self.lock();
            if !st.dirty {
                return;
            }
            st.dirty = false;
            let _ = st.table.save(&self.paths.agents_json());
            st.table.agents.values().map(|a| a.status()).collect()
        };
        let _ = hub(&self.paths, &HubRequest::Agents { agents });
    }

    fn set_state(st: &mut State, agent: &str, state: AgentState) {
        if let Some(r) = st.table.agents.get_mut(agent) {
            if r.state != state {
                r.state = state;
                st.dirty = true;
            }
            if state != AgentState::Working {
                r.turn_started = None;
            }
        }
    }

    // ------------------------------------------------------------------ starting agents

    /// Starts the lab's agents after (re)start: the Orchestrator always, and every live session
    /// that was running at the last Stop, on its saved session.
    pub fn boot(self: &Arc<Self>) {
        self.refresh_settings();
        let to_resume: Vec<String> = {
            let mut st = self.lock();
            if !st.table.agents.contains_key("orchestrator") {
                let s = st.roles.get(Role::Orchestrator);
                let rec = AgentRecord {
                    name: "orchestrator".into(),
                    role: Role::Orchestrator,
                    project: None,
                    worktree: None,
                    harness: s.harness,
                    model: s.model,
                    effort: s.effort,
                    cwd: "/lab".into(),
                    brief: String::new(),
                    started_by: "lab".into(),
                    session_id: None,
                    session_started: false,
                    state: AgentState::Starting,
                    resume_on_start: true,
                    restarts: 0,
                    created: now_s(),
                    pid: None,
                    queued_position: None,
                    turn_started: None,
                    last_event: None,
                    result: None,
                    warnings: Vec::new(),
                };
                st.table.agents.insert("orchestrator".into(), rec);
                st.dirty = true;
            }
            // No start wait survives a (re)start: the hub's queue entries go stale on their own.
            for r in st.table.agents.values_mut() {
                r.queued_position = None;
            }
            // Workers interrupted by the last Stop or crash are reported, not silently rerun.
            let interrupted: Vec<(String, String)> = st
                .table
                .agents
                .values()
                .filter(|a| !a.is_live() && a.state.is_alive())
                .map(|a| (a.name.clone(), a.started_by.clone()))
                .collect();
            for (w, by) in interrupted {
                Self::set_state(&mut st, &w, AgentState::Stopped);
                let _ = hub(
                    &self.paths,
                    &HubRequest::MailSend {
                        from: w.clone(),
                        to: by,
                        body: format!(
                            "Worker {w} was interrupted by a lab stop or crash; start it again if the task still needs it."
                        ),
                        kind: Kind::Result,
                        reply_to: None,
                    },
                );
            }
            st.table
                .agents
                .values()
                .filter(|a| a.is_live() && a.resume_on_start)
                .map(|a| a.name.clone())
                .collect()
        };
        for name in to_resume {
            if let Err(e) = self.start_live(&name) {
                self.note(&format!("{name} could not start: {e}"));
                let mut st = self.lock();
                Self::set_state(&mut st, &name, AgentState::Backoff);
                let d = Duration::from_secs(st.settings.sessions.backoff_initial_secs);
                st.backoff.insert(name, (Instant::now() + d, d));
            }
        }
        self.publish();
    }

    /// `team start`: records and starts a new agent.
    pub fn team_start(
        self: &Arc<Self>,
        caller: &str,
        req: crate::proto::TeamStart,
    ) -> Result<String, String> {
        self.refresh_settings();
        let role: Role = req.role.parse()?;
        if role == Role::Orchestrator {
            return Err("there is one Orchestrator per lab; it is started by the lab".into());
        }
        let caller_role = self.lock().table.agents.get(caller).map(|a| a.role);
        if !matches!(
            caller_role,
            Some(Role::Orchestrator) | Some(Role::Coordinator)
        ) && caller != "host"
        {
            return Err(format!(
                "{caller} cannot start agents; only the Orchestrator and the Coordinators run teams"
            ));
        }
        if role == Role::Coordinator && caller_role == Some(Role::Coordinator) {
            return Err(
                "a Coordinator cannot start another Coordinator; ask the Orchestrator".into(),
            );
        }
        let project = match (&req.project, caller_role) {
            (Some(p), _) => Some(p.clone()),
            (None, Some(Role::Coordinator)) => self
                .lock()
                .table
                .agents
                .get(caller)
                .and_then(|a| a.project.clone()),
            _ => None,
        };
        if let Some(p) = &project
            && !df_core::paths::valid_name(p)
        {
            return Err(format!("invalid project name \"{p}\""));
        }
        if role == Role::Coordinator && project.is_none() {
            return Err("a Coordinator needs --project".into());
        }
        if role == Role::Coordinator
            && let Some(p) = &project
        {
            self.sync_project(p);
        }
        let cwd = match (&project, &req.worktree) {
            (Some(p), Some(w)) => {
                if !df_core::paths::valid_name(w) {
                    return Err(format!("invalid worktree name \"{w}\""));
                }
                let dir = self
                    .paths
                    .lab
                    .join("projects")
                    .join(p)
                    .join("worktrees")
                    .join(w);
                if !dir.is_dir() {
                    return Err(format!(
                        "worktree {p}/{w} does not exist; create it with `dark-factory project worktree add {p} {w}`"
                    ));
                }
                format!("/lab/projects/{p}/worktrees/{w}")
            }
            (Some(p), None) => {
                let dir = self.paths.lab.join("projects").join(p);
                let _ = std::fs::create_dir_all(&dir);
                format!("/lab/projects/{p}")
            }
            (None, Some(_)) => return Err("--worktree needs --project".into()),
            (None, None) => "/lab".into(),
        };
        let brief = match req.brief.strip_prefix('@') {
            Some(file) => {
                std::fs::read_to_string(self.paths.lab.join(file.trim_start_matches("/lab/")))
                    .or_else(|_| std::fs::read_to_string(file))
                    .map_err(|e| format!("cannot read brief {file}: {e}"))?
            }
            None => req.brief.clone(),
        };
        if brief.trim().is_empty() && !role.is_leading() {
            return Err("a worker needs a --brief with everything it must know".into());
        }
        let (name, harness) = {
            let st = self.lock();
            let s = st.roles.get(role);
            let harness: HarnessId = match &req.harness {
                Some(h) => h.parse()?,
                None => s.harness,
            };
            let name = match &req.name {
                Some(n) if df_core::paths::valid_name(n) => n.clone(),
                Some(n) => return Err(format!("invalid agent name \"{n}\"")),
                None => st.table.new_name(role, project.as_deref()),
            };
            if let Some(existing) = st.table.agents.get(&name)
                && (existing.state.is_alive() || st.run.contains_key(&name))
            {
                return Err(format!("{name} is already running"));
            }
            (name, harness)
        };
        let bin = self.paths.harness_binary(harness);
        if !bin.exists() {
            return Err(format!(
                "{role} is set to {harness}, which is not installed; install or log in, or pick another harness in Settings"
            ));
        }
        let (model, effort) = {
            let st = self.lock();
            let s = st.roles.get(role);
            let same = s.harness == harness;
            (
                req.model.clone().unwrap_or(if same {
                    s.model.clone()
                } else {
                    default_model(harness)
                }),
                req.effort
                    .clone()
                    .or(if same { s.effort.clone() } else { None }),
            )
        };
        let rec = AgentRecord {
            name: name.clone(),
            role,
            project,
            worktree: req.worktree.clone(),
            harness,
            model,
            effort,
            cwd,
            brief,
            started_by: caller.to_string(),
            session_id: None,
            session_started: false,
            state: AgentState::Starting,
            resume_on_start: role.is_leading(),
            restarts: 0,
            created: now_s(),
            pid: None,
            queued_position: None,
            turn_started: None,
            last_event: None,
            result: None,
            warnings: Vec::new(),
        };
        {
            let mut st = self.lock();
            st.table.agents.insert(name.clone(), rec);
            st.dirty = true;
        }
        let r = if role.is_leading() {
            self.start_live(&name)
        } else {
            self.start_worker(&name)
        };
        if let Err(e) = r {
            let mut st = self.lock();
            st.table.agents.remove(&name);
            st.dirty = true;
            drop(st);
            self.publish();
            return Err(e);
        }
        self.publish();
        self.report_override(caller, &name, role);
        Ok(name)
    }

    /// Running agents of the asker's slot kind (a dead runtime waiting for a restart does
    /// not count): one worker and one coordinator run at a time.
    fn running_of_kind(st: &State, role: Role) -> u32 {
        let kind = SlotKind::of(role);
        st.run
            .iter()
            .filter(|(_, r)| r.pid > 0)
            .filter(|(name, _)| {
                st.table
                    .agents
                    .get(*name)
                    .is_some_and(|a| SlotKind::of(a.role) == kind)
            })
            .count() as u32
    }

    /// A queued ask is not a failure: the start waits (`defer_start`) until the hub grants it.
    fn slot(&self, name: &str, harness: HarnessId, role: Role) -> SlotOutcome {
        let running = Self::running_of_kind(&self.lock(), role);
        let reply = hub(
            &self.paths,
            &HubRequest::Slot {
                agent: name.into(),
                harness: harness.as_str().into(),
                running,
                worker: !role.is_leading(),
                role: Some(role),
            },
        );
        if !reply.ok {
            return SlotOutcome::Refused(
                reply
                    .error
                    .unwrap_or_else(|| "the host refused the agent slot".into()),
            );
        }
        match reply.data.get("answer").and_then(|a| a.as_str()) {
            Some("granted") => SlotOutcome::Granted,
            Some("queued") => SlotOutcome::Queued {
                position: reply
                    .data
                    .get("position")
                    .and_then(|p| p.as_u64())
                    .unwrap_or(0) as u32,
            },
            _ => SlotOutcome::Refused(
                reply
                    .data
                    .get("reason")
                    .and_then(|r| r.as_str())
                    .unwrap_or("the host refused the agent slot")
                    .to_string(),
            ),
        }
    }

    /// A start the hub queued: the agent keeps its place (visible as its `queued_position`)
    /// while a wait thread re-asks about every poll until the slot is granted, the ask is
    /// refused, or a stop or the lab shutdown cancels it. The start that queued it answers
    /// `Ok`: the start is pending, not failed.
    fn defer_start(self: &Arc<Self>, name: &str, position: u32, kind: PendingStart) {
        let id = {
            let mut st = self.lock();
            st.wait_seq += 1;
            let id = st.wait_seq;
            if let Some(r) = st.table.agents.get_mut(name) {
                r.queued_position = Some(position);
            }
            // A newer ask for the same agent replaces the wait: the old thread bows out.
            st.waiting.insert(name.into(), id);
            st.dirty = true;
            id
        };
        let me = self.clone();
        let name = name.to_string();
        thread::spawn(move || me.wait_for_slot(&name, kind, id));
    }

    /// The wait behind a queued start. Never holds the state lock while sleeping or asking,
    /// so the supervisor keeps serving every other request; and it re-asks well inside the
    /// hub's stale drop, so a waiting ask keeps its place. Whoever removes the wait (a stop,
    /// the shutdown, a newer ask for the same agent) sends the hub its `SlotCancel` — and so
    /// does this thread when it finds the wait taken over, because its own ask was already
    /// in flight and re-queued the agent after that cancel.
    fn wait_for_slot(self: Arc<Self>, name: &str, kind: PendingStart, id: u64) {
        loop {
            thread::sleep(slot_poll());
            let (harness, role) = {
                let st = self.lock();
                if st.stopping || st.waiting.get(name).is_none_or(|&w| w != id) {
                    return;
                }
                match st.table.agents.get(name) {
                    Some(r) => (r.harness, r.role),
                    None => return,
                }
            };
            match self.slot(name, harness, role) {
                SlotOutcome::Granted => {
                    if !self.claim_wait(name, id) {
                        // No longer our wait: the ask was in flight while a stop, the
                        // shutdown or a newer ask cancelled it, so it may have reached the
                        // hub after that cancel. Ours undoes whatever it left in the queue.
                        let _ = hub(&self.paths, &HubRequest::SlotCancel { agent: name.into() });
                        return;
                    }
                    // The grant is ours: start without asking again. The grant already took
                    // the agent out of the hub's queue; a second ask would queue it behind
                    // the agents still waiting (and two waiters would queue each other
                    // forever, so neither would ever start).
                    let r = match kind {
                        PendingStart::Live => self.start_live_with(name, true),
                        PendingStart::Worker => self.start_worker_with(name, true),
                    };
                    if let Err(e) = r {
                        self.start_gave_up(name, kind, e);
                    }
                    return;
                }
                SlotOutcome::Queued { position } => {
                    let mut st = self.lock();
                    if st.waiting.get(name).is_some_and(|&w| w == id) {
                        if let Some(r) = st.table.agents.get_mut(name) {
                            r.queued_position = Some(position);
                            st.dirty = true;
                        }
                    } else {
                        // Same race, other outcome: the in-flight ask put the agent back
                        // into the hub's queue after whoever took the wait cancelled it.
                        // Undo that from here; the record keeps the place they cleared.
                        drop(st);
                        let _ = hub(&self.paths, &HubRequest::SlotCancel { agent: name.into() });
                        return;
                    }
                }
                SlotOutcome::Refused(reason) => {
                    if !self.claim_wait(name, id) {
                        return;
                    }
                    self.start_gave_up(name, kind, reason);
                    return;
                }
            }
        }
    }

    /// Takes the wait back under the lock, so a concurrent stop, shutdown or newer ask wins
    /// the race instead of a second start. Clears the queued place with it.
    fn claim_wait(&self, name: &str, id: u64) -> bool {
        let mut st = self.lock();
        let mine = st.waiting.get(name).is_some_and(|&w| w == id);
        if mine {
            st.waiting.remove(name);
            if let Some(r) = st.table.agents.get_mut(name) {
                r.queued_position = None;
            }
            st.dirty = true;
        }
        mine
    }

    /// A pending start ends without the agent running: a worker's job failed for good (its
    /// owner is told, since the start itself already answered `queued`), a live session goes
    /// to backoff for the tick to retry. The hub's queue entry goes with the wait.
    fn start_gave_up(self: &Arc<Self>, name: &str, kind: PendingStart, reason: String) {
        let owner = {
            let mut st = self.lock();
            let owner = st.table.agents.get(name).map(|r| r.started_by.clone());
            if let Some(r) = st.table.agents.get_mut(name)
                && r.state.is_alive()
            {
                r.queued_position = None;
                match kind {
                    PendingStart::Worker => {
                        r.state = AgentState::Failed;
                        r.result = Some(reason.chars().take(4000).collect());
                    }
                    PendingStart::Live => {
                        Self::set_state(&mut st, name, AgentState::Backoff);
                        let d = Duration::from_secs(st.settings.sessions.backoff_initial_secs);
                        st.backoff.insert(name.into(), (Instant::now() + d, d));
                    }
                }
                st.dirty = true;
            }
            owner
        };
        let _ = hub(&self.paths, &HubRequest::SlotCancel { agent: name.into() });
        self.note(&format!(
            "{name} gave up waiting for the agent slot: {reason}"
        ));
        if kind == PendingStart::Worker
            && let Some(by) = owner
        {
            let _ = hub(
                &self.paths,
                &HubRequest::MailSend {
                    from: name.into(),
                    to: by,
                    body: format!("Worker {name} never started: {reason}"),
                    kind: Kind::Result,
                    reply_to: None,
                },
            );
        }
    }

    fn launch_for(&self, st: &State, rec: &AgentRecord) -> Launch {
        Launch {
            role: rec.role,
            agent: rec.name.clone(),
            program: self.paths.harness_binary(rec.harness),
            model: rec.model.clone(),
            effort: rec.effort.clone(),
            home: PathBuf::from("/lab/home").join(&rec.name),
            cwd: PathBuf::from(&rec.cwd),
            system_prompt: st.profile.instructions(rec.role),
            max_turns: (!rec.is_live()).then_some(st.settings.sessions.worker_max_turns),
        }
    }

    fn spawn(
        &self,
        rec: &AgentRecord,
        spec: &df_harness::CommandSpec,
    ) -> Result<std::process::Child, String> {
        let cwd = self
            .paths
            .lab
            .join(spec.cwd.strip_prefix("/lab").unwrap_or(&spec.cwd));
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .env_clear()
            .envs(&spec.env)
            .current_dir(if self.paths.lab == Path::new("/lab") {
                spec.cwd.clone()
            } else {
                cwd
            })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let _ = std::fs::create_dir_all(self.paths.agent_dir(&rec.name));
        let launch_record = json!({"argv": spec.argv(), "cwd": spec.cwd, "ts": now_s()});
        let _ = df_core::fsutil::write_json_atomic(
            &self.paths.agent_dir(&rec.name).join("launch.json"),
            &launch_record,
            0o600,
        );
        df_sandbox::exec::spawn_tracked(&mut cmd).map_err(|e| {
            format!(
                "cannot start {} for {}: {e}",
                spec.program.display(),
                rec.name
            )
        })
    }

    fn prepare_home(&self, st: &State, rec: &AgentRecord, launch: &Launch) -> Result<(), String> {
        let h = adapter(rec.harness);
        let stage = self.paths.login_dir.join(rec.harness.as_str());
        df_sandbox::home::prepare(&self.paths.homes(), h.as_ref(), &st.profile, launch, &stage)
            .map(|_| ())
            .map_err(|e| format!("cannot prepare home of {}: {e}", rec.name))
    }

    /// Starts (or restarts) a live session, resuming its saved session when there is one.
    pub fn start_live(self: &Arc<Self>, name: &str) -> Result<(), String> {
        self.start_live_with(name, false)
    }

    /// `granted`: the caller already holds the hub's slot grant — the wait thread of a
    /// queued start, whose grant took the agent out of the hub's queue. The ask is skipped:
    /// a second one would queue the agent behind the waiters still in line.
    fn start_live_with(self: &Arc<Self>, name: &str, granted: bool) -> Result<(), String> {
        self.refresh_settings();
        let (rec, harness) = {
            let st = self.lock();
            let rec = st
                .table
                .agents
                .get(name)
                .cloned()
                .ok_or_else(|| format!("no agent {name}"))?;
            (rec.clone(), rec.harness)
        };
        // Role settings are read at the moment of use: a changed roles.toml applies to this start.
        let rec = {
            let mut st = self.lock();
            if rec.role == Role::Orchestrator {
                let s = st.roles.get(Role::Orchestrator);
                if let Some(r) = st.table.agents.get_mut(name) {
                    if r.harness != s.harness {
                        r.session_id = None;
                        r.session_started = false;
                    }
                    r.harness = s.harness;
                    r.model = s.model;
                    r.effort = s.effort;
                }
            }
            st.table.agents.get(name).cloned().expect("record")
        };
        // The model and effort are validated against the harness's list before launching.
        let rec = self.validate_model(name, rec);
        if !self.paths.harness_binary(rec.harness).exists() {
            return Err(format!(
                "{} is set to {}, which is not installed; install or log in, or pick another harness in Settings",
                rec.role, rec.harness
            ));
        }
        if !granted {
            match self.slot(name, harness, rec.role) {
                SlotOutcome::Granted => {}
                SlotOutcome::Refused(reason) => return Err(reason),
                SlotOutcome::Queued { position } => {
                    self.defer_start(name, position, PendingStart::Live);
                    return Ok(());
                }
            }
        }
        let h = adapter(rec.harness);
        // A session with a finished turn is resumed. One that never finished a turn holds no
        // conversation: it starts again on a fresh id (its old id may already exist in the store).
        let session = match (&rec.session_id, rec.session_started) {
            (Some(id), true) => SessionStart::Resume { id: id.clone() },
            _ => SessionStart::New {
                id: uuid::Uuid::new_v4().to_string(),
            },
        };
        let (launch, spec) = {
            let st = self.lock();
            let launch = self.launch_for(&st, &rec);
            self.prepare_home(&st, &rec, &launch)?;
            let spec = h.live_command(&st.profile, &launch, &session);
            (launch, spec)
        };
        let mut child = self.spawn(&rec, &spec)?;
        let pid = child.id() as i32;
        let mut proto = h.live_protocol(&launch, &session);
        let mut stdin = child.stdin.take();
        if let Some(i) = stdin.as_mut() {
            for line in proto.start() {
                let _ = writeln!(i, "{line}");
            }
        }
        let resumed = matches!(session, SessionStart::Resume { .. });
        let generation = {
            let mut st = self.lock();
            st.generation += 1;
            let generation = st.generation;
            let mut queue = VecDeque::new();
            if !resumed {
                // A fresh session gets a short brief of its memory scope, never a dump.
                if let Some(brief) = self.memory_brief(&rec) {
                    queue.push_back(Delivery {
                        mail_id: None,
                        from: "lab".into(),
                        text: brief,
                        internal: Some(Internal::Brief),
                        attempts: 0,
                    });
                }
                if rec.role == Role::Coordinator && !rec.brief.trim().is_empty() {
                    queue.push_back(Delivery {
                        mail_id: None,
                        from: rec.started_by.clone(),
                        text: rec.brief.clone(),
                        internal: None,
                        attempts: 0,
                    });
                }
            }
            // A handover seed waiting in the old runtime survives the restart.
            if let Some(old) = st.run.remove(name) {
                for d in old.current.into_iter().chain(old.queue) {
                    if d.internal != Some(Internal::Brief) || !resumed {
                        queue.push_back(d);
                    }
                }
            }
            st.run.insert(
                name.to_string(),
                Runtime {
                    generation,
                    pid,
                    stdin,
                    proto: Some(proto),
                    queue,
                    current: None,
                    last_event: Instant::now(),
                    expected_exit: false,
                    streamed: String::new(),
                    started: Instant::now(),
                    resumed,
                },
            );
            let has_work = st.run.get(name).is_some_and(|rt| !rt.queue.is_empty());
            if let Some(r) = st.table.agents.get_mut(name) {
                r.pid = Some(pid);
                r.session_id = Some(session.id().to_string());
                r.state = if has_work {
                    AgentState::Starting
                } else {
                    AgentState::Idle
                };
                r.resume_on_start = true;
                r.last_event = Some(now_s());
            }
            st.dirty = true;
            generation
        };
        self.note(&format!(
            "{name} started: {} {} pid {pid} ({})",
            rec.harness,
            rec.model,
            if resumed {
                format!("resumed session {}", session.id())
            } else {
                format!("new session {}", session.id())
            }
        ));
        self.watch(name, generation, child);
        Ok(())
    }

    fn memory_brief(&self, rec: &AgentRecord) -> Option<String> {
        let caller = match rec.role {
            Role::Orchestrator => Caller::orchestrator(),
            Role::Coordinator => Caller {
                agent: rec.name.clone(),
                role: Role::Coordinator,
                project: rec.project.clone(),
            },
            _ => return None,
        };
        let m = Memory::open(&self.paths.memory_db()).ok()?;
        let b = m.brief(&caller, 600).ok()?;
        (b.lines().count() > 1).then(|| format!("[lab] Start-up brief. You are {} in the Dark Factory lab.\n\n{b}\nAcknowledge briefly.", rec.name))
    }

    /// Starts a worker's one-shot job.
    fn start_worker(self: &Arc<Self>, name: &str) -> Result<(), String> {
        self.start_worker_with(name, false)
    }

    /// `granted`: as `start_live_with` — the wait thread of a queued start holds the grant.
    fn start_worker_with(self: &Arc<Self>, name: &str, granted: bool) -> Result<(), String> {
        let rec = self
            .lock()
            .table
            .agents
            .get(name)
            .cloned()
            .ok_or("no such agent")?;
        // The model and effort are validated against the harness's list before launching.
        let rec = self.validate_model(name, rec);
        if !granted {
            match self.slot(name, rec.harness, rec.role) {
                SlotOutcome::Granted => {}
                SlotOutcome::Refused(reason) => return Err(reason),
                SlotOutcome::Queued { position } => {
                    self.defer_start(name, position, PendingStart::Worker);
                    return Ok(());
                }
            }
        }
        let h = adapter(rec.harness);
        let spec = {
            let st = self.lock();
            let launch = self.launch_for(&st, &rec);
            self.prepare_home(&st, &rec, &launch)?;
            h.oneshot_command(&st.profile, &launch, &rec.brief)
        };
        let mut child = self.spawn(&rec, &spec)?;
        drop(child.stdin.take());
        let pid = child.id() as i32;
        {
            let mut st = self.lock();
            st.stopped_by.remove(name);
            st.generation += 1;
            let generation = st.generation;
            st.run.insert(
                name.into(),
                Runtime {
                    generation,
                    pid,
                    stdin: None,
                    proto: None,
                    queue: VecDeque::new(),
                    current: None,
                    last_event: Instant::now(),
                    expected_exit: false,
                    streamed: String::new(),
                    started: Instant::now(),
                    resumed: false,
                },
            );
            if let Some(r) = st.table.agents.get_mut(name) {
                r.pid = Some(pid);
                r.state = AgentState::Working;
                r.turn_started = Some(now_s());
            }
            st.dirty = true;
        }
        self.transcript(
            name,
            &format!("brief from {}: {}", rec.started_by, rec.brief),
        );
        let me = self.clone();
        let name = name.to_string();
        thread::spawn(move || me.run_worker(&name, rec, child));
        Ok(())
    }

    fn run_worker(self: Arc<Self>, name: &str, rec: AgentRecord, mut child: std::process::Child) {
        let mut out = child.stdout.take().expect("piped");
        let mut err = child.stderr.take().expect("piped");
        let eh = thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        let h = adapter(rec.harness);
        // Read as it comes: each step the harness reports goes to the transcript right away.
        let mut stdout = String::new();
        let mut reader = BufReader::new(&mut out);
        let mut buf = Vec::new();
        while matches!(reader.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
            let line = String::from_utf8_lossy(&buf);
            for step in h.oneshot_steps(&line) {
                self.transcript(name, &format!("step: {step}"));
            }
            stdout.push_str(&line);
            buf.clear();
        }
        let status = child.wait();
        df_sandbox::exec::untrack(child.id() as i32);
        let stderr = eh.join().unwrap_or_default();
        let code = status.as_ref().ok().and_then(|s| s.code());
        let result = h.parse_oneshot(&stdout, &stderr, code);
        let _ = OwnerLog::new(self.paths.agent_dir(name).join("stderr.log")).append(&stderr);
        self.record_usage(&rec, &result, 1);
        self.check_native_state(name, rec.harness);
        // A stop request is remembered apart from the run, which `team_stop` may already have
        // dropped by the time the process is gone.
        let (stopped, stopped_by) = {
            let mut st = self.lock();
            let by = st.stopped_by.remove(name);
            let expected = st.run.get(name).is_some_and(|r| r.expected_exit);
            (by.is_some() || expected, by)
        };
        if !result.ok
            && !stopped
            && result.effort_rejected
            && let Some(effort) = rec.effort.clone()
        {
            match self.retry_without_effort(name, &rec, &effort) {
                Ok(()) => return,
                Err(e) => self.note(&format!("{name}: could not run again without effort: {e}")),
            }
        }
        // A model the harness refuses is retried once on the validated or fallback one, behind
        // a model list refreshed past its TTL.
        let failure = result
            .login_problem
            .clone()
            .or_else(|| result.error.clone())
            .unwrap_or_default();
        if !result.ok && !stopped && invalid_model_selection(&failure) {
            match self.retry_with_validated_model(name, &rec) {
                Ok(()) => return,
                Err(e) => self.note(&format!(
                    "{name}: could not run again with a validated model: {e}"
                )),
            }
        }
        if !result.ok && !stopped {
            let detail = result
                .login_problem
                .clone()
                .or_else(|| result.error.clone())
                .unwrap_or_else(|| "no reason given".into());
            let _ = hub(
                &self.paths,
                &HubRequest::TurnFailed {
                    agent: name.into(),
                    exit_code: code,
                    detail,
                },
            );
        }
        let summary = if result.ok {
            result.text.clone()
        } else if stopped {
            format!(
                "STOPPED by {} before it finished; it did not fail.",
                stopped_by.as_deref().unwrap_or("the lab")
            )
        } else {
            format!(
                "FAILED: {}{}",
                limit_note(result.usage_limit.as_ref()),
                result.login_problem.or(result.error).unwrap_or_default()
            )
        };
        self.transcript(
            name,
            &format!(
                "result ({}): {summary}",
                if result.ok {
                    "ok"
                } else if stopped {
                    "stopped"
                } else {
                    "failed"
                }
            ),
        );
        {
            let mut st = self.lock();
            st.run.remove(name);
            if let Some(r) = st.table.agents.get_mut(name) {
                r.pid = None;
                r.result = Some(summary.chars().take(4000).collect());
                r.state = if stopped {
                    AgentState::Stopped
                } else if result.ok {
                    AgentState::Done
                } else {
                    AgentState::Failed
                };
                r.turn_started = None;
            }
            st.dirty = true;
        }
        if !stopped
            && self
                .lock()
                .followups
                .get(name)
                .is_some_and(|f| !f.is_empty())
            && let Err(e) = self.start_followup(name)
        {
            self.note(&format!("{name}: follow-up could not start: {e}"));
        }
        {
            let body = format!(
                "Worker {name} ({}) {}:\n\n{summary}",
                rec.role,
                if result.ok {
                    "finished ok"
                } else if stopped {
                    "was stopped"
                } else {
                    "finished with a failure"
                }
            );
            let _ = hub(
                &self.paths,
                &HubRequest::MailSend {
                    from: name.into(),
                    to: rec.started_by.clone(),
                    body: body.clone(),
                    kind: Kind::Result,
                    reply_to: None,
                },
            );
            // Task results are written to the team's memory without anyone having to remember.
            if let Some(p) = &rec.project
                && let Ok(m) = Memory::open(&self.paths.memory_db())
            {
                let caller = Caller {
                    agent: rec.started_by.clone(),
                    role: Role::Coordinator,
                    project: Some(p.clone()),
                };
                let _ = m.add(
                    &caller,
                    NewEntry {
                        scope: Scope::Project(p.clone()),
                        shared: false,
                        source: Source::Task,
                        title: format!("{name} result"),
                        body: summary.chars().take(4000).collect(),
                        links: vec![format!("/lab/home/{name}/.df/transcript.log")],
                    },
                );
            }
        }
        self.publish();
    }

    /// Runs a worker again at its model's default effort, after the harness refused the effort
    /// level it was given (the run did no work). The user is told, since the level comes from
    /// their Settings or from the one who started the worker.
    fn retry_without_effort(
        self: &Arc<Self>,
        name: &str,
        rec: &AgentRecord,
        effort: &str,
    ) -> Result<(), String> {
        self.transcript(
            name,
            &format!(
                "{} has no `{effort}` effort level: running again at the model's default effort",
                rec.model
            ),
        );
        {
            let mut st = self.lock();
            st.run.remove(name);
            if let Some(r) = st.table.agents.get_mut(name) {
                r.effort = None;
                r.pid = None;
            }
            st.dirty = true;
        }
        let _ = hub(
            &self.paths,
            &HubRequest::Audit {
                actor: "df-init".into(),
                action: "effort_fallback".into(),
                detail: serde_json::json!({
                    "agent": name,
                    "harness": rec.harness.as_str(),
                    "model": rec.model,
                    "effort": effort,
                }),
            },
        );
        let _ = hub(
            &self.paths,
            &HubRequest::MailSend {
                from: "lab".into(),
                to: "user".into(),
                body: format!(
                    "{name} ({}) was started on {} {} with effort `{effort}`, which that model \
                     does not have. It runs at the model's default effort instead. Pick an \
                     effort the model offers in Settings to avoid this.",
                    rec.role, rec.harness, rec.model
                ),
                kind: Kind::Report,
                reply_to: None,
            },
        );
        self.start_worker(name)
    }

    /// Runs a worker again after the harness refused its model (`invalid model selection`): the
    /// model list is refreshed past its TTL, the model and effort revalidated, and the worker
    /// retried once with what that gives. A list that still offers the recorded pair is final:
    /// nothing is retried, so this never loops.
    fn retry_with_validated_model(
        self: &Arc<Self>,
        name: &str,
        rec: &AgentRecord,
    ) -> Result<(), String> {
        let list = self
            .harness_models(rec.harness, true)
            .ok_or("the refreshed model list could not be read")?;
        let (model, effort) =
            validate_launch(rec.harness, rec.model.clone(), rec.effort.clone(), &list);
        if model == rec.model && effort == rec.effort {
            return Err(format!(
                "the refreshed list still offers {} `{}`",
                rec.harness, rec.model
            ));
        }
        self.transcript(
            name,
            &format!(
                "{} refused `{}`: running again on `{model}`",
                rec.harness, rec.model
            ),
        );
        {
            let mut st = self.lock();
            st.run.remove(name);
            if let Some(r) = st.table.agents.get_mut(name) {
                r.model = model.clone();
                r.effort = effort.clone();
                r.pid = None;
            }
            st.dirty = true;
        }
        let _ = hub(
            &self.paths,
            &HubRequest::Audit {
                actor: "df-init".into(),
                action: "model_fallback".into(),
                detail: json!({
                    "agent": name,
                    "harness": rec.harness.as_str(),
                    "refused": rec.model,
                    "model": model,
                    "effort": effort,
                }),
            },
        );
        let again = if model != rec.model {
            format!("It runs on `{model}` instead.")
        } else {
            format!(
                "It runs at the model's default effort instead: {model} has no `{}` effort level.",
                rec.effort.as_deref().unwrap_or_default()
            )
        };
        let _ = hub(
            &self.paths,
            &HubRequest::MailSend {
                from: "lab".into(),
                to: "user".into(),
                body: format!(
                    "{name} ({}) was started on {} `{}`, which the harness refused. {again} Pick \
                     what the harness offers in Settings to avoid this.",
                    rec.role, rec.harness, rec.model
                ),
                kind: Kind::Report,
                reply_to: None,
            },
        );
        self.start_worker(name)
    }

    /// Starts a worker's follow-up job: a fresh one-shot whose brief holds everything.
    fn start_followup(self: &Arc<Self>, name: &str) -> Result<(), String> {
        let msgs = self.lock().followups.remove(name).unwrap_or_default();
        if msgs.is_empty() {
            return Ok(());
        }
        {
            let mut st = self.lock();
            let r = st.table.agents.get_mut(name).ok_or("no such agent")?;
            let previous = r.result.clone().unwrap_or_default();
            let notes: String = msgs
                .iter()
                .map(|(f, m)| format!("- from {f}: {m}\n"))
                .collect();
            r.brief = format!(
                "{}\n\n## Your previous result\n\n{previous}\n\n## Follow-up\n\n{notes}",
                r.brief
            );
            r.result = None;
            st.dirty = true;
        }
        self.start_worker(name)
    }

    fn record_usage(&self, rec: &AgentRecord, r: &TurnResult, turns: u64) {
        let record = df_hub::usage::UsageRecord {
            ts: Utc::now(),
            harness: rec.harness,
            model: rec.model.clone(),
            role: rec.role,
            agent: rec.name.clone(),
            team: rec.project.clone(),
            project: rec.project.clone(),
            tokens: r.usage.total(),
            turns,
            duration_ms: r.duration_ms.unwrap_or(0),
        };
        let _ = hub(&self.paths, &HubRequest::Usage { record });
    }

    /// agy 1.5.18 cannot remove its subagent, schedule and knowledge tools (docs/spike.md):
    /// after every agy turn, the agent home is scanned for the state those tools create. What is
    /// found goes to the supervisor log (via the hub) and to the agent's status warnings; a clean
    /// run creates none of it, so there is nothing to report.
    fn check_native_state(self: &Arc<Self>, name: &str, harness: HarnessId) {
        if harness != HarnessId::Agy {
            return;
        }
        let findings = df_harness::agy::forbidden_state_created(&self.paths.homes().join(name));
        let fresh: Vec<String> = {
            let mut st = self.lock();
            let Some(r) = st.table.agents.get_mut(name) else {
                return;
            };
            let fresh = findings
                .iter()
                .filter(|f| !r.warnings.contains(f))
                .cloned()
                .collect();
            r.warnings = findings;
            st.dirty = true;
            fresh
        };
        for w in fresh {
            let line = format!("agy state the lab profile forbids: {w}");
            self.note(&format!("{name}: {line}"));
            let _ = hub(
                &self.paths,
                &HubRequest::SupervisorNote {
                    agent: name.into(),
                    detail: line,
                },
            );
        }
        self.publish();
    }

    // ------------------------------------------------------------------ live session I/O

    fn watch(self: &Arc<Self>, name: &str, generation: u64, mut child: std::process::Child) {
        let out = child.stdout.take().expect("piped");
        let err = child.stderr.take().expect("piped");
        let me = self.clone();
        let n = name.to_string();
        thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                me.on_line(&n, generation, &line);
            }
        });
        let n = name.to_string();
        let errlog = OwnerLog::new(self.paths.agent_dir(name).join("stderr.log"));
        let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
        let t2 = tail.clone();
        thread::spawn(move || {
            for line in BufReader::new(err).lines() {
                let Ok(line) = line else { break };
                let _ = errlog.append(&line);
                let mut t = t2.lock().unwrap_or_else(|e| e.into_inner());
                t.push_back(line);
                if t.len() > 20 {
                    t.pop_front();
                }
            }
        });
        let me = self.clone();
        thread::spawn(move || {
            let status = child.wait();
            df_sandbox::exec::untrack(child.id() as i32);
            thread::sleep(Duration::from_millis(50));
            let tail: Vec<String> = tail
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect();
            me.on_exit(&n, generation, status.ok(), tail.join("\n"));
        });
    }

    fn write_lines(rt: &mut Runtime, lines: Vec<String>) {
        if let Some(i) = rt.stdin.as_mut() {
            for l in lines {
                if writeln!(i, "{l}").and_then(|_| i.flush()).is_err() {
                    break;
                }
            }
        }
    }

    fn on_line(self: &Arc<Self>, name: &str, generation: u64, line: &str) {
        let mut ended = Vec::new();
        {
            let mut st = self.lock();
            let Some(rt) = st.run.get_mut(name) else {
                return;
            };
            if rt.generation != generation {
                return;
            }
            rt.last_event = Instant::now();
            let Some(proto) = rt.proto.as_mut() else {
                return;
            };
            let (events, writes) = proto.on_line(line);
            Self::write_lines(rt, writes);
            let mut session = None;
            let mut fatal = None;
            let mut rates = Vec::new();
            for e in events {
                match e {
                    LiveEvent::SessionId(id) => session = Some(id),
                    LiveEvent::TextDelta(t) => rt.streamed.push_str(&t),
                    LiveEvent::TurnEnded(r) => ended.push(r),
                    LiveEvent::Rate(r) => rates.push(r),
                    LiveEvent::Fatal(f) => fatal = Some(f),
                    _ => {}
                }
            }
            let harness = st.table.agents.get(name).map(|r| r.harness);
            if let Some(r) = st.table.agents.get_mut(name) {
                r.last_event = Some(now_s());
                if let Some(id) = session
                    && r.session_id.as_deref() != Some(&id)
                {
                    r.session_id = Some(id);
                }
                if r.state == AgentState::Hung {
                    r.state = AgentState::Working;
                }
            }
            st.dirty = true;
            drop(st);
            for r in rates {
                if let Some(h) = harness {
                    let _ = hub(
                        &self.paths,
                        &HubRequest::Rate {
                            rate: df_hub::usage::ReportedRate {
                                harness: h,
                                utilization: r.utilization,
                                resets_at: r.resets_at,
                                ts: Utc::now(),
                            },
                        },
                    );
                }
            }
            if let Some(f) = fatal {
                self.note(&format!("{name}: {f}"));
                let _ = hub(
                    &self.paths,
                    &HubRequest::TurnFailed {
                        agent: name.into(),
                        exit_code: None,
                        detail: f,
                    },
                );
            }
        }
        for r in ended {
            self.on_turn_end(name, r);
        }
    }

    fn on_turn_end(self: &Arc<Self>, name: &str, mut r: TurnResult) {
        let (rec, delivery, handover_limit) = {
            let mut st = self.lock();
            let limit = st.settings.sessions.handover_tokens;
            let Some(rt) = st.run.get_mut(name) else {
                return;
            };
            let streamed = std::mem::take(&mut rt.streamed);
            if r.text.trim().is_empty() {
                r.text = streamed;
            }
            let d = rt.current.take();
            let rec = st.table.agents.get(name).cloned();
            if let Some(rec) = st.table.agents.get_mut(name) {
                rec.session_started = true;
                if let Some(id) = &r.session_id {
                    rec.session_id = Some(id.clone());
                }
            }
            Self::set_state(&mut st, name, AgentState::Idle);
            st.dirty = true;
            (rec, d, limit)
        };
        let Some(rec) = rec else { return };
        self.record_usage(&rec, &r, 1);
        self.check_native_state(name, rec.harness);
        let Some(d) = delivery else { return };
        self.transcript(
            name,
            &format!(
                "turn {} ({}): {}",
                if r.ok { "ok" } else { "failed" },
                d.from,
                r.text.chars().take(2000).collect::<String>()
            ),
        );
        if !r.ok {
            // A login problem is reported as such, with the harness's own reason.
            let detail = format!(
                "{}{}",
                limit_note(r.usage_limit.as_ref()),
                r.login_problem
                    .clone()
                    .or_else(|| r.error.clone())
                    .unwrap_or_else(|| "no reason given".into())
            );
            let _ = hub(
                &self.paths,
                &HubRequest::TurnFailed {
                    agent: name.into(),
                    exit_code: None,
                    detail: detail.clone(),
                },
            );
            if d.from == "user" {
                let _ = hub(
                    &self.paths,
                    &HubRequest::MailSend {
                        from: name.into(),
                        to: "user".into(),
                        body: format!("The turn failed: {}", df_core::redact::redact(&detail)),
                        kind: Kind::TurnError,
                        reply_to: d.mail_id.clone(),
                    },
                );
            }
        } else if d.from == "user" {
            let _ = hub(
                &self.paths,
                &HubRequest::MailSend {
                    from: name.into(),
                    to: "user".into(),
                    body: r.text.clone(),
                    kind: Kind::Chat,
                    reply_to: d.mail_id.clone(),
                },
            );
        }
        if let Some(id) = &d.mail_id {
            let _ = hub(
                &self.paths,
                &HubRequest::MailAck {
                    mailbox: name.into(),
                    id: id.clone(),
                },
            );
        }
        match d.internal {
            Some(Internal::HandoverRequest) if r.ok => self.finish_handover(name, &rec, &r.text),
            _ => {
                let over = r.context_tokens.is_some_and(|c| c > handover_limit);
                if over && d.internal.is_none() {
                    self.note(&format!("{name}: context {} tokens is past the handover limit {handover_limit}; asking for a handover summary", r.context_tokens.unwrap_or(0)));
                    if let Some(rt) = self.lock().run.get_mut(name) {
                        rt.queue.push_front(Delivery {
                            mail_id: None,
                            from: "lab".into(),
                            text: "[lab] Your conversation is long. Write a handover summary for your successor session: the user's facts and preferences, decisions and their reasons, work in progress, open questions and next steps. Be complete but concise; it is all the next session will see besides the lab memory.".into(),
                            internal: Some(Internal::HandoverRequest),
                            attempts: 0,
                        });
                    }
                }
            }
        }
        self.publish();
        self.pump();
    }

    /// Ends the old session and starts a fresh one whose first message is the handover summary.
    fn finish_handover(self: &Arc<Self>, name: &str, rec: &AgentRecord, summary: &str) {
        if let Ok(m) = Memory::open(&self.paths.memory_db()) {
            let (caller, scope) = match rec.role {
                Role::Orchestrator => (Caller::orchestrator(), Scope::Lab),
                _ => (
                    Caller {
                        agent: rec.name.clone(),
                        role: Role::Coordinator,
                        project: rec.project.clone(),
                    },
                    Scope::Project(rec.project.clone().unwrap_or_default()),
                ),
            };
            let _ = m.add(
                &caller,
                NewEntry {
                    scope,
                    shared: false,
                    source: Source::Handover,
                    title: format!(
                        "handover of {name} session {}",
                        rec.session_id.clone().unwrap_or_default()
                    ),
                    body: summary.chars().take(df_memory::MAX_BODY - 64).collect(),
                    links: vec![],
                },
            );
        }
        self.note(&format!(
            "{name}: handover written; starting a fresh session from it"
        ));
        {
            let mut st = self.lock();
            if let Some(rt) = st.run.get_mut(name) {
                rt.expected_exit = true;
                rt.queue.push_front(Delivery {
                    mail_id: None,
                    from: "lab".into(),
                    text: format!("[lab] This session continues a previous one. Handover summary from your previous session:\n\n{summary}"),
                    internal: Some(Internal::HandoverSeed),
                    attempts: 0,
                });
            }
            if let Some(r) = st.table.agents.get_mut(name) {
                r.session_id = None;
                r.session_started = false;
            }
        }
        self.stop_process(name, Duration::from_secs(5));
        let mut seed = None;
        {
            let mut st = self.lock();
            if let Some(rt) = st.run.remove(name) {
                seed = Some(rt.queue);
            }
        }
        if let Err(e) = self.start_live(name) {
            self.note(&format!(
                "{name}: fresh session after handover failed to start: {e}"
            ));
            return;
        }
        if let Some(q) = seed
            && let Some(rt) = self.lock().run.get_mut(name)
        {
            for d in q.into_iter().rev() {
                if d.internal != Some(Internal::Brief) {
                    rt.queue.push_front(d);
                }
            }
        }
        self.pump();
    }

    fn on_exit(
        self: &Arc<Self>,
        name: &str,
        generation: u64,
        status: Option<std::process::ExitStatus>,
        stderr_tail: String,
    ) {
        use std::os::unix::process::ExitStatusExt;
        let (expected, stopping, in_turn, resumed_quick, rec) = {
            let mut st = self.lock();
            let Some(rt) = st.run.get(name) else { return };
            if rt.generation != generation {
                return;
            }
            let rt = st.run.get(name).expect("runtime");
            let info = (
                rt.expected_exit,
                st.stopping,
                rt.current.is_some(),
                rt.resumed && rt.started.elapsed() < Duration::from_secs(10),
                st.table.agents.get(name).cloned(),
            );
            if let Some(rt) = st.run.get_mut(name) {
                rt.pid = 0;
                rt.stdin = None;
            }
            if let Some(r) = st.table.agents.get_mut(name) {
                r.pid = None;
            }
            st.dirty = true;
            info
        };
        let Some(rec) = rec else { return };
        let code = status.and_then(|s| s.code());
        let signal = status.and_then(|s| s.signal());
        let why = format!(
            "{name} exited ({}){}",
            code.map_or_else(
                || format!("signal {}", signal.unwrap_or(0)),
                |c| format!("exit {c}")
            ),
            if stderr_tail.trim().is_empty() {
                String::new()
            } else {
                format!(": {}", stderr_tail.trim())
            }
        );
        if expected || stopping {
            let mut st = self.lock();
            if let Some(rt) = st.run.get(name)
                && rt.generation == generation
                && st.stopping
            {
                st.run.remove(name);
            }
            return;
        }
        self.note(&why);
        if in_turn {
            let _ = hub(
                &self.paths,
                &HubRequest::TurnFailed {
                    agent: name.into(),
                    exit_code: code,
                    detail: why.clone(),
                },
            );
            // A turn killed once (OOM, a kill) is retried on the resumed session. A message whose
            // turn crashes twice is answered with the reason (the user can Retry) and
            // acknowledged, so a message that crashes the harness cannot crash it forever.
            let d = self
                .lock()
                .run
                .get_mut(name)
                .and_then(|rt| rt.current.take());
            let d = match d {
                Some(mut d) if d.attempts == 0 => {
                    d.attempts += 1;
                    if let Some(rt) = self.lock().run.get_mut(name) {
                        rt.queue.push_front(d);
                    }
                    None
                }
                other => other,
            };
            if let Some(d) = d {
                if d.from == "user" {
                    let _ = hub(
                        &self.paths,
                        &HubRequest::MailSend {
                            from: name.into(),
                            to: "user".into(),
                            body: format!(
                                "The turn failed: {}",
                                df_core::status::turn_error_line(name, code)
                            ),
                            kind: Kind::TurnError,
                            reply_to: d.mail_id.clone(),
                        },
                    );
                }
                if let Some(id) = &d.mail_id {
                    let _ = hub(
                        &self.paths,
                        &HubRequest::MailAck {
                            mailbox: name.into(),
                            id: id.clone(),
                        },
                    );
                }
            }
        }
        // A resume that fails at once because the session is truly gone starts fresh, with a warning.
        let gone = resumed_quick
            && (stderr_tail.contains("No conversation found")
                || stderr_tail.to_lowercase().contains("session not found")
                || stderr_tail.contains("not found"));
        let mut st = self.lock();
        if gone {
            self.note(&format!(
                "warning: {name}'s saved session {} is gone; starting a fresh session",
                rec.session_id.clone().unwrap_or_default()
            ));
            if let Some(r) = st.table.agents.get_mut(name) {
                r.session_id = None;
                r.session_started = false;
            }
        }
        let (delay, restarts) = {
            let initial = Duration::from_secs(st.settings.sessions.backoff_initial_secs);
            let cap = Duration::from_secs(st.settings.sessions.backoff_cap_secs);
            let prev = st.backoff.get(name).map(|b| b.1);
            let d = if gone {
                Duration::ZERO
            } else {
                prev.map_or(initial, |p| (p * 2).min(cap))
            };
            let restarts = st.table.agents.get(name).map_or(0, |r| r.restarts) + 1;
            (d, restarts)
        };
        let max = st.settings.sessions.max_restarts;
        if let Some(r) = st.table.agents.get_mut(name) {
            r.restarts = restarts;
            r.state = if restarts > max {
                AgentState::Failed
            } else {
                AgentState::Backoff
            };
        }
        if restarts > max {
            self.note(&format!(
                "{name} failed {restarts} times in a row; giving up until the next lab start"
            ));
            st.run.remove(name);
        } else {
            st.backoff
                .insert(name.into(), (Instant::now() + delay, delay));
        }
        st.dirty = true;
    }

    /// Delivers queued messages into idle live sessions.
    pub fn pump(self: &Arc<Self>) {
        let mut st = self.lock();
        if st.stopping {
            return;
        }
        let names: Vec<String> = st.run.keys().cloned().collect();
        for name in names {
            let Some(rt) = st.run.get_mut(&name) else {
                continue;
            };
            if rt.proto.is_none() || rt.current.is_some() || rt.expected_exit {
                continue;
            }
            let Some(d) = rt.queue.pop_front() else {
                continue;
            };
            let lines = rt.proto.as_mut().expect("live").send(&d.text);
            Self::write_lines(rt, lines);
            rt.current = Some(d.clone());
            rt.last_event = Instant::now();
            rt.streamed.clear();
            if let Some(r) = st.table.agents.get_mut(&name) {
                r.state = AgentState::Working;
                r.turn_started = Some(now_s());
            }
            st.dirty = true;
            let text: String = d.text.chars().take(2000).collect();
            drop(st);
            self.transcript(&name, &format!("message from {}: {text}", d.from));
            if d.from == "user" && name == "orchestrator" {
                // The user's facts are written to the lab memory without the agent having to remember.
                if let Ok(m) = Memory::open(&self.paths.memory_db()) {
                    let _ = m.add(
                        &Caller::orchestrator(),
                        NewEntry {
                            scope: Scope::Lab,
                            shared: false,
                            source: Source::User,
                            title: "user message".into(),
                            body: d.text.chars().take(4000).collect(),
                            links: d.mail_id.iter().map(|i| format!("mail:{i}")).collect(),
                        },
                    );
                }
            }
            st = self.lock();
        }
    }

    /// One supervision tick: new mail, deliveries, hang detection, backoff restarts, heartbeat.
    pub fn tick(self: &Arc<Self>) {
        // New mail for every live session.
        let live: Vec<String> = self
            .lock()
            .run
            .iter()
            .filter(|(_, r)| r.proto.is_some())
            .map(|(n, _)| n.clone())
            .collect();
        for name in live {
            let reply = hub(
                &self.paths,
                &HubRequest::MailPending {
                    mailbox: name.clone(),
                },
            );
            let Ok(msgs) = serde_json::from_value::<Vec<df_hub::mail::Message>>(reply.data) else {
                continue;
            };
            let mut st = self.lock();
            let seen = st.seen_mail.entry(name.clone()).or_default().clone();
            let Some(rt) = st.run.get_mut(&name) else {
                continue;
            };
            let mut added = Vec::new();
            for m in msgs {
                let queued = rt
                    .queue
                    .iter()
                    .chain(rt.current.iter())
                    .any(|d| d.mail_id.as_deref() == Some(&m.id));
                if queued || seen.contains(&m.id) {
                    continue;
                }
                let text = match m.kind {
                    Kind::Result | Kind::Report => format!("[{} → {}] {}", m.from, name, m.body),
                    _ if m.from != "user" => format!("[message from {}] {}", m.from, m.body),
                    _ => m.body.clone(),
                };
                rt.queue.push_back(Delivery {
                    mail_id: Some(m.id.clone()),
                    from: m.from.clone(),
                    text,
                    internal: None,
                    attempts: 0,
                });
                added.push(m.id);
            }
            st.seen_mail.entry(name.clone()).or_default().extend(added);
        }
        // Hang detection: a turn with no event for longer than the hang limit.
        let hang = Duration::from_secs(self.lock().settings.sessions.hang_secs);
        let hung: Vec<String> = {
            let mut st = self.lock();
            let names: Vec<String> = st
                .run
                .iter()
                .filter(|(_, r)| {
                    r.proto.is_some()
                        && r.current.is_some()
                        && !r.expected_exit
                        && r.last_event.elapsed() > hang
                })
                .map(|(n, _)| n.clone())
                .collect();
            for n in &names {
                Self::set_state(&mut st, n, AgentState::Hung);
            }
            names
        };
        if !hung.is_empty() {
            self.publish();
        }
        for n in hung {
            self.note(&format!(
                "{n} is hung: no event for {}s in a turn; restarting it on the same session",
                hang.as_secs()
            ));
            let _ = hub(
                &self.paths,
                &HubRequest::TurnFailed {
                    agent: n.clone(),
                    exit_code: None,
                    detail: format!("{n} hung: no output for {}s", hang.as_secs()),
                },
            );
            let pid = self.lock().run.get(&n).map(|r| r.pid).filter(|p| *p > 0);
            if let Some(pid) = pid {
                // SAFETY: killing the agent's own process group; on_exit restarts it.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
        }
        // Backoff restarts.
        let due: Vec<String> = {
            let st = self.lock();
            if st.stopping {
                Vec::new()
            } else {
                st.backoff
                    .iter()
                    .filter(|(_, (t, _))| *t <= Instant::now())
                    .map(|(n, _)| n.clone())
                    .collect()
            }
        };
        for n in due {
            let keep = {
                let mut st = self.lock();
                let b = st.backoff.get(&n).copied();
                if let Some(r) = st.table.agents.get_mut(&n) {
                    r.state = AgentState::Restarting;
                }
                st.dirty = true;
                b
            };
            match self.start_live(&n) {
                Ok(()) => {
                    // Keep the backoff step until the session proves itself for a while.
                    let me = self.clone();
                    let name = n.clone();
                    thread::spawn(move || {
                        thread::sleep(Duration::from_secs(60));
                        let mut st = me.lock();
                        if st.run.contains_key(&name) {
                            st.backoff.remove(&name);
                        }
                    });
                    let mut st = self.lock();
                    if let Some(b) = keep {
                        st.backoff.insert(
                            n.clone(),
                            (Instant::now() + Duration::from_secs(86400 * 365), b.1),
                        );
                    }
                }
                Err(e) => {
                    self.note(&format!("{n} restart failed: {e}"));
                    let mut st = self.lock();
                    let cap = Duration::from_secs(st.settings.sessions.backoff_cap_secs);
                    let next = keep.map_or(Duration::from_secs(5), |b| (b.1 * 2).min(cap));
                    st.backoff.insert(n.clone(), (Instant::now() + next, next));
                    Self::set_state(&mut st, &n, AgentState::Backoff);
                }
            }
        }
        self.pump();
        self.publish();
    }

    /// The Orchestrator heartbeat: sent while its process runs and is not hung.
    pub fn heartbeat(&self) {
        let alive = {
            let st = self.lock();
            st.run.contains_key("orchestrator")
                && st
                    .table
                    .agents
                    .get("orchestrator")
                    .is_some_and(|r| r.state != AgentState::Hung)
        };
        if alive {
            let _ = hub(&self.paths, &HubRequest::Heartbeat);
        }
    }

    // ------------------------------------------------------------------ team commands

    pub fn send(self: &Arc<Self>, from: &str, to: &str, message: &str) -> Result<(), String> {
        let exists = self
            .lock()
            .table
            .agents
            .get(to)
            .map(|a| (a.is_live(), a.state));
        match exists {
            None => return Err(format!("no agent {to}")),
            Some((false, state)) => {
                // Workers have no session: the message becomes a fresh follow-up job, with the
                // original brief, the previous result and the message in its brief.
                let running = self.lock().run.contains_key(to);
                if running {
                    self.lock()
                        .followups
                        .entry(to.into())
                        .or_default()
                        .push((from.into(), message.into()));
                    self.transcript(to, &format!("follow-up queued from {from}: {message}"));
                    return Ok(());
                }
                if state == AgentState::Stopped {
                    return Err(format!("{to} was stopped; start a new worker"));
                }
                self.lock()
                    .followups
                    .entry(to.into())
                    .or_default()
                    .push((from.into(), message.into()));
                return self.start_followup(to);
            }
            _ => {}
        }
        let r = hub(
            &self.paths,
            &HubRequest::MailSend {
                from: from.into(),
                to: to.into(),
                body: message.into(),
                kind: Kind::Chat,
                reply_to: None,
            },
        );
        if !r.ok {
            return Err(r.error.unwrap_or_default());
        }
        Ok(())
    }

    pub fn status(&self, agent: Option<&str>) -> Result<serde_json::Value, String> {
        let st = self.lock();
        match agent {
            Some(a) => st
                .table
                .agents
                .get(a)
                .map(|r| json!(r.status()))
                .ok_or_else(|| format!("no agent {a}")),
            None => Ok(json!(
                st.table
                    .agents
                    .values()
                    .map(|r| r.status())
                    .collect::<Vec<_>>()
            )),
        }
    }

    pub fn logs(&self, agent: &str, lines: usize) -> Result<String, String> {
        let rec = self
            .lock()
            .table
            .agents
            .get(agent)
            .cloned()
            .ok_or_else(|| format!("no agent {agent}"))?;
        let t = std::fs::read_to_string(self.paths.agent_dir(agent).join("transcript.log"))
            .unwrap_or_default();
        let mut out: Vec<&str> = t.lines().rev().take(lines).collect();
        out.reverse();
        let mut s = out.join("\n");
        if let Some(r) = rec.result {
            s.push_str(&format!("\n\nresult: {r}"));
        }
        Ok(s)
    }

    /// Stops one agent's process: closed stdin, then SIGTERM, then SIGKILL.
    fn stop_process(&self, name: &str, grace: Duration) {
        let pid = {
            let mut st = self.lock();
            let Some(rt) = st.run.get_mut(name) else {
                return;
            };
            rt.expected_exit = true;
            drop(rt.stdin.take());
            rt.pid
        };
        if pid <= 0 {
            return;
        }
        let gone = |pid: i32| {
            !df_core::fsutil::pid_alive(pid)
                || std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .is_ok_and(|s| s.split(") ").nth(1).is_some_and(|r| r.starts_with('Z')))
        };
        let wait = |pid: i32, d: Duration| {
            let end = Instant::now() + d;
            while Instant::now() < end && !gone(pid) {
                thread::sleep(Duration::from_millis(25));
            }
            gone(pid)
        };
        if wait(pid, grace) {
            return;
        }
        // SAFETY: signalling the agent's own process group.
        unsafe { libc::kill(-pid, libc::SIGTERM) };
        if wait(pid, grace) {
            return;
        }
        // SAFETY: as above.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        wait(pid, Duration::from_secs(5));
    }

    /// Stops an agent on `by`'s request; the stop is audited, and a worker's result names who
    /// stopped it. A start still waiting for its slot is abandoned with it.
    pub fn team_stop(self: &Arc<Self>, name: &str, done: bool, by: &str) -> Result<(), String> {
        let (running, role, queued) = {
            let mut st = self.lock();
            let Some(rec) = st.table.agents.get(name) else {
                return Err(format!("no agent {name}"));
            };
            let (role, worker) = (rec.role, !rec.is_live());
            let running = st.run.contains_key(name);
            let queued = st.waiting.remove(name).is_some();
            if running && worker {
                st.stopped_by.insert(name.into(), by.into());
            }
            if queued && let Some(r) = st.table.agents.get_mut(name) {
                r.queued_position = None;
                st.dirty = true;
            }
            (running, role, queued)
        };
        if queued {
            // The wait thread bows out on its own; the hub's queue entry goes now.
            let _ = hub(&self.paths, &HubRequest::SlotCancel { agent: name.into() });
        }
        if running || queued {
            let _ = hub(
                &self.paths,
                &HubRequest::Audit {
                    actor: by.into(),
                    action: "agent_stop".into(),
                    detail: serde_json::json!({"agent": name, "role": role.to_string()}),
                },
            );
        }
        let grace = Duration::from_secs(self.lock().settings.sessions.stop_grace_secs);
        self.stop_process(name, grace);
        let mut st = self.lock();
        st.run.remove(name);
        st.backoff.remove(name);
        if let Some(r) = st.table.agents.get_mut(name) {
            r.resume_on_start = false;
            r.pid = None;
            r.state = if done {
                AgentState::Done
            } else {
                AgentState::Stopped
            };
        }
        st.dirty = true;
        drop(st);
        self.publish();
        Ok(())
    }

    /// Brings the project's integration branch from GitHub into its clone, in the background, so
    /// a new Coordinator plans on current code: merges made outside the lab reach it too.
    fn sync_project(self: &Arc<Self>, project: &str) {
        if !self
            .paths
            .lab
            .join("projects")
            .join(project)
            .join("repo/.git")
            .exists()
        {
            return;
        }
        let sup = Arc::clone(self);
        let project = project.to_string();
        thread::spawn(move || {
            let r = hub(
                &sup.paths,
                &HubRequest::Broker {
                    request: df_hub::broker::BrokerRequest::Sync {
                        project: project.clone(),
                    },
                    agent: "df-init".into(),
                },
            );
            let outcome = if r.ok {
                "synced".to_string()
            } else {
                format!("not synced: {}", r.error.unwrap_or_default())
            };
            let _ = sup.log.append(&format!("{project}: clone {outcome}"));
        });
    }

    /// Stops every running agent of a project on `by`'s request. Returns their names.
    pub fn stop_project(self: &Arc<Self>, project: &str, by: &str) -> Vec<String> {
        let names: Vec<String> = self
            .lock()
            .table
            .agents
            .values()
            .filter(|r| r.project.as_deref() == Some(project) && r.state.is_alive())
            .map(|r| r.name.clone())
            .collect();
        for n in &names {
            let _ = self.team_stop(n, false, by);
        }
        names
    }

    /// Stops a live agent once it is idle: used when its project is delivered or cancelled, from
    /// inside the agent's own last turn. Gives up after an hour of work.
    pub fn stop_when_idle(self: &Arc<Self>, name: &str) {
        if !self.lock().table.agents.contains_key(name) {
            return;
        }
        let sup = Arc::clone(self);
        let name = name.to_string();
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3600);
            // Let the turn that asked for it end first.
            thread::sleep(Duration::from_millis(500));
            loop {
                let state = sup.lock().table.agents.get(&name).map(|a| a.state);
                match state {
                    Some(s) if !s.is_alive() => return,
                    Some(AgentState::Idle) | None => break,
                    _ if Instant::now() > deadline => return,
                    _ => thread::sleep(Duration::from_millis(500)),
                }
            }
            let _ = sup
                .log
                .append(&format!("{name}: project finished; stopping"));
            let _ = sup.team_stop(&name, true, "df-init");
        });
    }

    pub fn team_restart(self: &Arc<Self>, name: &str) -> Result<(), String> {
        let live = self
            .lock()
            .table
            .agents
            .get(name)
            .map(|a| a.is_live())
            .ok_or_else(|| format!("no agent {name}"))?;
        if !live {
            return Err(format!("{name} is a worker; start a new one instead"));
        }
        if self.lock().run.contains_key(name) {
            let grace = Duration::from_secs(self.lock().settings.sessions.stop_grace_secs);
            self.stop_process(name, grace);
            thread::sleep(Duration::from_millis(100));
            self.lock().run.remove(name);
        }
        self.lock().backoff.remove(name);
        let r = self.start_live(name);
        self.publish();
        r
    }

    /// The branch task branches start from and pull requests target (`develop` by default).
    /// From the settings last read: asking the hub here would deadlock when the hub itself is the
    /// caller (it holds its lock while it waits for the init).
    pub fn integration_branch(&self) -> String {
        self.lock().settings.broker.integration_branch.clone()
    }

    /// Tells the user when an agent starts on another harness or model than its role's setting:
    /// the user's role settings are never replaced silently.
    fn report_override(&self, caller: &str, name: &str, role: Role) {
        if caller == "host" {
            return;
        }
        let (configured, actual) = {
            let st = self.lock();
            let s = st.roles.get(role);
            let Some(rec) = st.table.agents.get(name) else {
                return;
            };
            (
                (s.harness, s.model.clone()),
                (rec.harness, rec.model.clone()),
            )
        };
        if configured == actual {
            return;
        }
        let body = format!(
            "{caller} started {name} on {} {} instead of the {role} setting {} {}. Change it in Settings if this should be the default, or tell {caller} to keep to the setting.",
            actual.0, actual.1, configured.0, configured.1
        );
        let _ = hub(
            &self.paths,
            &HubRequest::Audit {
                actor: caller.into(),
                action: "role_override".into(),
                detail: serde_json::json!({
                    "agent": name,
                    "role": role.to_string(),
                    "configured": format!("{} {}", configured.0, configured.1),
                    "actual": format!("{} {}", actual.0, actual.1),
                }),
            },
        );
        let _ = hub(
            &self.paths,
            &HubRequest::MailSend {
                from: caller.into(),
                to: "user".into(),
                body,
                kind: Kind::Report,
                reply_to: None,
            },
        );
    }

    /// Lab Stop: every live session finishes its current turn (up to a timeout), then every agent
    /// is stopped (closed stdin, SIGTERM, SIGKILL). Files are kept; live sessions that were running
    /// are marked to resume at the next start.
    pub fn shutdown(self: &Arc<Self>) {
        let (turn_timeout, grace, waiting) = {
            let mut st = self.lock();
            st.stopping = true;
            // Every waiting start is cancelled with the stop; no queued place survives it.
            let waiting: Vec<String> = st.waiting.keys().cloned().collect();
            st.waiting.clear();
            for r in st.table.agents.values_mut() {
                r.queued_position = None;
            }
            (
                Duration::from_secs(st.settings.sessions.stop_turn_timeout_secs),
                Duration::from_secs(st.settings.sessions.stop_grace_secs),
                waiting,
            )
        };
        for n in waiting {
            let _ = hub(&self.paths, &HubRequest::SlotCancel { agent: n });
        }
        self.note("lab stop: waiting for turns in progress to finish");
        let end = Instant::now() + turn_timeout;
        while Instant::now() < end
            && self
                .lock()
                .run
                .values()
                .any(|r| r.proto.is_some() && r.current.is_some())
        {
            thread::sleep(Duration::from_millis(50));
        }
        self.note("lab stop: stopping every agent");
        let names: Vec<String> = self.lock().run.keys().cloned().collect();
        let handles: Vec<_> = names
            .into_iter()
            .map(|n| {
                let me = self.clone();
                thread::spawn(move || me.stop_process(&n, grace))
            })
            .collect();
        for h in handles {
            let _ = h.join();
        }
        let mut st = self.lock();
        let names: Vec<String> = st.table.agents.keys().cloned().collect();
        for n in names {
            let r = st.table.agents.get_mut(&n).expect("record");
            r.pid = None;
            if r.state.is_alive() || matches!(r.state, AgentState::Backoff | AgentState::Restarting)
            {
                r.state = AgentState::Stopped;
            }
        }
        st.run.clear();
        st.dirty = true;
        drop(st);
        self.publish();
    }

    pub fn caller_of_pid(&self, mut pid: i32) -> Option<String> {
        let st = self.lock();
        let by_pid: BTreeMap<i32, String> = st
            .run
            .iter()
            .filter(|(_, r)| r.pid > 0)
            .map(|(n, r)| (r.pid, n.clone()))
            .collect();
        for _ in 0..64 {
            if let Some(n) = by_pid.get(&pid) {
                return Some(n.clone());
            }
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let ppid: i32 = stat
                .rsplit(") ")
                .next()?
                .split_whitespace()
                .nth(1)?
                .parse()
                .ok()?;
            if ppid <= 1 {
                return None;
            }
            pid = ppid;
        }
        None
    }

    pub fn record(&self, name: &str) -> Option<AgentRecord> {
        self.lock().table.agents.get(name).cloned()
    }
}

fn default_model(h: HarnessId) -> String {
    match h {
        HarnessId::ClaudeCode => "sonnet",
        HarnessId::OpenCode => "opencode-go/deepseek-v4.1-flash",
        HarnessId::Agy => "gemini-3.8-flash-medium",
        HarnessId::Codex => "gpt-5.4-mini",
    }
    .into()
}

/// Checks a launch's model and effort against the harness's model list: a model the harness no
/// longer offers falls back to the harness default, an effort that model does not offer is
/// dropped (the harness would refuse the run before any work). An empty list decides nothing.
fn validate_launch(
    h: HarnessId,
    model: String,
    effort: Option<String>,
    list: &[Model],
) -> (String, Option<String>) {
    if list.is_empty() {
        return (model, effort);
    }
    let model = match list.iter().find(|m| m.id == model) {
        Some(_) => model,
        None => default_model(h),
    };
    let offered = list
        .iter()
        .find(|m| m.id == model)
        .map(|m| m.efforts.as_slice())
        .unwrap_or(&[]);
    let effort = effort.filter(|e| offered.iter().any(|x| x == e));
    (model, effort)
}

/// Whether a harness failure text is the refusal of the model selection itself (the run never
/// started), whatever model or harness wording wraps it.
fn invalid_model_selection(detail: &str) -> bool {
    detail
        .to_ascii_lowercase()
        .contains("invalid model selection")
}

/// Names a plan usage limit the harness reported, so whoever reads the failure knows the turn
/// hit the plan's limit. The lab does not pause or retry for it: the reader decides.
fn limit_note(limit: Option<&df_harness::UsageLimit>) -> String {
    limit.map_or_else(String::new, |l| {
        let reset = l.resets_at.map_or_else(String::new, |t| {
            format!(
                ", resets at {}",
                t.with_timezone(&chrono::Local).format("%H:%M")
            )
        });
        format!("the harness reported a usage limit{reset}; the lab does not pause for it. ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offered_model_and_effort_are_kept() {
        let list = vec![Model::new("gemini-3.8-flash", &["medium", "high"])];
        let (m, e) = validate_launch(
            HarnessId::Agy,
            "gemini-3.8-flash".into(),
            Some("high".into()),
            &list,
        );
        assert_eq!(m, "gemini-3.8-flash");
        assert_eq!(e.as_deref(), Some("high"));
    }

    #[test]
    fn a_model_the_harness_no_longer_offers_falls_back_to_its_default() {
        let list = vec![Model::new("gemini-4.0-pro", &["high"])];
        let (m, e) = validate_launch(
            HarnessId::Agy,
            "gemini-3.8-flash-high".into(),
            Some("high".into()),
            &list,
        );
        assert_eq!(m, "gemini-3.8-flash-medium");
        // The fallback model's list entry does not offer the effort either: dropped.
        assert_eq!(e, None);
    }

    #[test]
    fn an_effort_the_model_does_not_offer_is_dropped() {
        let list = vec![Model::new("glm-5.3", &["low", "high", "max"])];
        let (m, e) = validate_launch(
            HarnessId::OpenCode,
            "glm-5.3".into(),
            Some("medium".into()),
            &list,
        );
        assert_eq!(m, "glm-5.3");
        assert_eq!(e, None);
        // A model with no effort setting drops any effort.
        let list = vec![Model::new("gpt-5.4-mini", &[])];
        let (_, e) = validate_launch(
            HarnessId::Codex,
            "gpt-5.4-mini".into(),
            Some("medium".into()),
            &list,
        );
        assert_eq!(e, None);
    }

    #[test]
    fn an_empty_list_decides_nothing() {
        let (m, e) = validate_launch(
            HarnessId::Agy,
            "gemini-3.8-flash-high".into(),
            Some("high".into()),
            &[],
        );
        assert_eq!(m, "gemini-3.8-flash-high");
        assert_eq!(e.as_deref(), Some("high"));
    }

    #[test]
    fn a_model_refusal_is_recognized_harness_wording_and_case_aside() {
        assert!(invalid_model_selection(
            "invalid model selection gemini-3.8-flash-high"
        ));
        assert!(invalid_model_selection(
            "Error: Invalid Model Selection: unknown id"
        ));
        assert!(!invalid_model_selection("Variant unavailable for glm-5.3"));
        assert!(!invalid_model_selection(""));
    }

    // ---------------------------------------------------------------- waiting for a slot

    use std::os::unix::net::{UnixListener, UnixStream};

    /// The slot tests set the one global poll interval; this keeps them from racing each
    /// other's value (they run in parallel by default).
    static SLOT_TESTS: Mutex<()> = Mutex::new(());

    /// What the fake hub saw: every slot ask (in order) and every cancel.
    #[derive(Default)]
    struct HubLog {
        /// Scripted slot answers, one per ask: `queued:1`, `granted`, `refused:<reason>`.
        answers: std::collections::VecDeque<String>,
        /// The answer once the script runs out (empty means `granted`).
        default: String,
        asks: Vec<String>,
        cancels: Vec<String>,
        /// Hold the next slot ask until that agent's cancel arrives: the test's stop then
        /// lands while the ask is in flight.
        gate_next: bool,
    }

    /// A hub socket that answers every request `ok`, except the scripted slot asks. The
    /// listener is bound before the call returns, so the supervisor can connect at once.
    fn fake_hub(dir: &Path) -> (Arc<Mutex<HubLog>>, PathBuf) {
        let socket = dir.join("hub.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let log = Arc::new(Mutex::new(HubLog::default()));
        let shared = log.clone();
        thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let log = shared.clone();
                thread::spawn(move || answer_hub(conn, &log));
            }
        });
        (log, socket)
    }

    fn answer_hub(conn: UnixStream, log: &Mutex<HubLog>) {
        let mut reader = BufReader::new(&conn);
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            return;
        };
        let op = v
            .get("op")
            .and_then(|o| o.as_str())
            .unwrap_or_default()
            .to_string();
        let mut conn = conn;
        let reply = match op.as_str() {
            "slot" => {
                let agent = v
                    .get("agent")
                    .and_then(|a| a.as_str())
                    .unwrap_or_default()
                    .to_string();
                let (gated, answer) = {
                    let mut l = log.lock().unwrap();
                    l.asks.push(agent.clone());
                    let gated = l.gate_next && !l.cancels.contains(&agent);
                    if gated {
                        l.gate_next = false;
                    }
                    match l.answers.pop_front() {
                        Some(a) => (gated, a),
                        None if !l.default.is_empty() => (gated, l.default.clone()),
                        None => (gated, "granted".into()),
                    }
                };
                if gated {
                    // The ask stays in flight until the agent's cancel arrives (or the
                    // wait gives up on its own, so a broken test cannot hang forever).
                    let end = Instant::now() + Duration::from_secs(30);
                    while Instant::now() < end && !log.lock().unwrap().cancels.contains(&agent) {
                        thread::sleep(Duration::from_millis(2));
                    }
                }
                let data = match answer.split_once(':') {
                    Some(("queued", p)) => {
                        json!({"answer": "queued", "position": p.parse::<u64>().unwrap_or(1)})
                    }
                    Some(("refused", reason)) => json!({"answer": "refused", "reason": reason}),
                    _ => json!({"answer": "granted"}),
                };
                HubReply::ok(data)
            }
            "slot_cancel" => {
                let agent = v
                    .get("agent")
                    .and_then(|a| a.as_str())
                    .unwrap_or_default()
                    .to_string();
                log.lock().unwrap().cancels.push(agent);
                HubReply::ok(json!({"removed": true}))
            }
            "settings" => HubReply::ok(json!({
                "sessions": {"stop_grace_secs": 1, "backoff_initial_secs": 1}
            })),
            "models" => HubReply::ok(json!([])),
            _ => HubReply::ok(serde_json::Value::Null),
        };
        let _ = writeln!(
            conn,
            "{}",
            serde_json::to_string(&reply).unwrap_or_default()
        );
        let _ = conn.shutdown(std::net::Shutdown::Both);
    }

    /// What the queue hub saw: the agents it granted, in grant order.
    #[derive(Default)]
    struct QueueLog {
        grants: Vec<String>,
    }

    /// A hub whose slot and slot-cancel are the real `Control` queue (one worker and one
    /// coordinator at a time, FIFO per kind) backed by its own control.json — the host
    /// hub's own logic, not a scripted answer.
    fn queue_hub(dir: &Path) -> (Arc<Mutex<QueueLog>>, PathBuf) {
        let socket = dir.join("queue.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let control_dir = dir.join("control");
        std::fs::create_dir_all(&control_dir).unwrap();
        let log = Arc::new(Mutex::new(QueueLog::default()));
        let shared = log.clone();
        thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let (log, cdir) = (shared.clone(), control_dir.clone());
                thread::spawn(move || answer_queue_hub(conn, &log, &cdir));
            }
        });
        (log, socket)
    }

    fn answer_queue_hub(conn: UnixStream, log: &Mutex<QueueLog>, cdir: &Path) {
        use df_hub::control::{Control, SlotAnswer};
        let mut reader = BufReader::new(&conn);
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            return;
        };
        let op = v
            .get("op")
            .and_then(|o| o.as_str())
            .unwrap_or_default()
            .to_string();
        let mut conn = conn;
        let reply = match op.as_str() {
            "slot" => {
                let agent = v
                    .get("agent")
                    .and_then(|a| a.as_str())
                    .unwrap_or_default()
                    .to_string();
                let harness = v
                    .get("harness")
                    .and_then(|a| a.as_str())
                    .unwrap_or_default()
                    .to_string();
                let running = v.get("running").and_then(|a| a.as_u64()).unwrap_or(0) as u32;
                let worker = v.get("worker").and_then(|a| a.as_bool()).unwrap_or(false);
                let kind = match v.get("role").and_then(|r| r.as_str()) {
                    Some("orchestrator") => SlotKind::Orchestrator,
                    Some("coordinator") => SlotKind::Coordinator,
                    Some(_) => SlotKind::Worker,
                    None if worker => SlotKind::Worker,
                    None => SlotKind::Orchestrator,
                };
                // The control file is read, changed and saved under one lock, like the
                // host hub, which answers one request at a time.
                let answer = {
                    let mut l = log.lock().unwrap();
                    let now = Utc::now();
                    let mut control = Control::load(cdir);
                    let answer = control.slot(&agent, &harness, kind, running, now);
                    if matches!(answer, SlotAnswer::Granted) {
                        l.grants.push(agent.clone());
                    }
                    let _ = control.save(cdir);
                    answer
                };
                HubReply::ok(serde_json::to_value(&answer).unwrap())
            }
            "slot_cancel" => {
                let agent = v
                    .get("agent")
                    .and_then(|a| a.as_str())
                    .unwrap_or_default()
                    .to_string();
                let removed = {
                    let _g = log.lock().unwrap();
                    let mut control = Control::load(cdir);
                    let removed = control.cancel(&agent);
                    let _ = control.save(cdir);
                    removed
                };
                HubReply::ok(json!({"agent": agent, "removed": removed}))
            }
            "settings" => HubReply::ok(json!({
                "sessions": {"stop_grace_secs": 1, "backoff_initial_secs": 1}
            })),
            "models" => HubReply::ok(json!([])),
            _ => HubReply::ok(serde_json::Value::Null),
        };
        let _ = writeln!(
            conn,
            "{}",
            serde_json::to_string(&reply).unwrap_or_default()
        );
        let _ = conn.shutdown(std::net::Shutdown::Both);
    }

    /// A supervisor wired to the fake hub, with a stub harness binary that holds a process
    /// open: a start that is granted really launches one.
    fn test_supervisor(dir: &Path, socket: &Path) -> Arc<Supervisor> {
        use std::os::unix::fs::PermissionsExt as _;
        let paths = InitPaths {
            lab: dir.join("lab"),
            hub_socket: socket.to_path_buf(),
            harness_dir: dir.join("harness"),
            login_dir: dir.join("login"),
            profile_dir: dir.join("profile"),
        };
        for d in [
            "lab/state",
            "lab/run",
            "harness/claude-code",
            "login",
            "profile",
        ] {
            let _ = std::fs::create_dir_all(dir.join(d));
        }
        let bin = paths.harness_binary(HarnessId::ClaudeCode);
        std::fs::write(&bin, "#!/bin/sh\nexec /usr/bin/sleep 300\n").unwrap();
        let _ = std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755));
        Supervisor::new(paths)
    }

    fn start_req(role: Role, brief: &str) -> crate::proto::TeamStart {
        crate::proto::TeamStart {
            role: role.as_str().into(),
            project: None,
            worktree: None,
            harness: None,
            model: None,
            effort: None,
            brief: brief.into(),
            name: None,
        }
    }

    fn wait_until(secs: u64, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !f() {
            assert!(Instant::now() < end, "condition not reached in {secs}s");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_queued_start_waits_and_then_starts_the_agent() {
        let _slot_tests = SLOT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        SLOT_POLL_MS.store(20, Ordering::Relaxed);
        let dir = tempfile::tempdir().unwrap();
        let (log, socket) = fake_hub(dir.path());
        // The first ask is queued behind another worker; the slot is free from the next ask on.
        log.lock().unwrap().answers.push_back("queued:1".into());
        let sup = test_supervisor(dir.path(), &socket);
        let name = sup
            .team_start("host", start_req(Role::Coder, "build the thing"))
            .unwrap();
        // Queued, not failed: the start was accepted and the agent holds a visible place.
        {
            let st = sup.lock();
            let r = st.table.agents.get(&name).unwrap();
            assert_eq!(r.state, AgentState::Starting);
            assert_eq!(r.queued_position, Some(1));
            assert!(!st.run.contains_key(&name));
            assert!(st.waiting.contains_key(&name));
        }
        // The wait re-asks and, once granted, really starts the agent.
        wait_until(10, || sup.lock().run.contains_key(&name));
        let st = sup.lock();
        assert_eq!(
            st.table.agents.get(&name).unwrap().state,
            AgentState::Working
        );
        assert_eq!(st.table.agents.get(&name).unwrap().queued_position, None);
        drop(st);
        assert!(
            log.lock().unwrap().asks.len() >= 2,
            "the wait never re-asked"
        );
        let _ = sup.team_stop(&name, false, "host");
        assert_eq!(
            sup.lock().table.agents.get(&name).unwrap().state,
            AgentState::Stopped
        );
    }

    #[test]
    fn stopping_a_queued_agent_cancels_the_wait() {
        let _slot_tests = SLOT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        SLOT_POLL_MS.store(20, Ordering::Relaxed);
        let dir = tempfile::tempdir().unwrap();
        let (log, socket) = fake_hub(dir.path());
        log.lock().unwrap().default = "queued:1".into(); // never granted on its own
        let sup = test_supervisor(dir.path(), &socket);
        let name = sup
            .team_start("host", start_req(Role::Coder, "build the thing"))
            .unwrap();
        wait_until(10, || log.lock().unwrap().asks.len() >= 3); // the wait is polling
        let _ = sup.team_stop(&name, false, "host");
        {
            let st = sup.lock();
            assert!(!st.waiting.contains_key(&name));
            let r = st.table.agents.get(&name).unwrap();
            assert_eq!(r.state, AgentState::Stopped);
            assert_eq!(r.queued_position, None);
        }
        assert!(log.lock().unwrap().cancels.contains(&name));
        // Even a grant from here on cannot start it: the wait is abandoned.
        log.lock().unwrap().default = "granted".into();
        let asks = log.lock().unwrap().asks.len();
        thread::sleep(Duration::from_millis(200));
        assert_eq!(
            log.lock().unwrap().asks.len(),
            asks,
            "the cancelled wait kept asking"
        );
        assert!(!sup.lock().run.contains_key(&name));
    }

    /// Two waiters in the real FIFO queue: the first granted starts at once (a second ask
    /// would queue it behind the other waiter, and the two would queue each other forever,
    /// so neither would start), and the second starts only after the first's place frees.
    #[test]
    fn two_queued_waiters_start_in_fifo_order() {
        let _slot_tests = SLOT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // The wait threads' polls are spaced out, and the second's runs half a turn behind
        // the first's, so its re-asks always carry the running count the first's start has
        // already settled.
        SLOT_POLL_MS.store(1000, Ordering::Relaxed);
        let dir = tempfile::tempdir().unwrap();
        let (log, socket) = queue_hub(dir.path());
        let sup = test_supervisor(dir.path(), &socket);
        // The worker slot is held, so both new workers must queue behind it.
        let holder = sup
            .team_start("host", start_req(Role::Coder, "holds the slot"))
            .unwrap();
        wait_until(15, || sup.lock().run.contains_key(&holder));
        let first = sup
            .team_start("host", start_req(Role::Coder, "queued first"))
            .unwrap();
        thread::sleep(Duration::from_millis(500));
        let second = sup
            .team_start("host", start_req(Role::Coder, "queued second"))
            .unwrap();
        wait_until(15, || {
            let st = sup.lock();
            st.table.agents.get(&first).unwrap().queued_position == Some(1)
                && st.table.agents.get(&second).unwrap().queued_position == Some(2)
        });
        // Free the slot: the first waiter is granted and really starts.
        let _ = sup.team_stop(&holder, false, "host");
        wait_until(15, || sup.lock().run.contains_key(&first));
        // The second still waits while the first runs: the granted start never asked again.
        wait_until(15, || {
            let st = sup.lock();
            st.run.contains_key(&first)
                && !st.run.contains_key(&second)
                && st.table.agents.get(&second).unwrap().queued_position == Some(1)
        });
        let _ = sup.team_stop(&first, false, "host");
        wait_until(15, || sup.lock().run.contains_key(&second));
        // The queue granted them in FIFO order.
        let grants = log.lock().unwrap().grants.clone();
        let at = |n: &str| grants.iter().position(|g| g == n).expect("granted");
        assert!(
            at(&first) < at(&second),
            "grants out of FIFO order: {grants:?}"
        );
        let _ = sup.team_stop(&second, false, "host");
    }

    /// A stop that lands while the wait's ask is in flight: the ask re-queues the agent
    /// after the stop's cancel, so the wait thread must notice the wait is no longer its
    /// own, cancel that stale entry and leave the stopped record's cleared place alone.
    #[test]
    fn a_stop_racing_an_in_flight_ask_is_not_requeued() {
        let _slot_tests = SLOT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        SLOT_POLL_MS.store(20, Ordering::Relaxed);
        let dir = tempfile::tempdir().unwrap();
        let (log, socket) = fake_hub(dir.path());
        log.lock().unwrap().default = "queued:1".into(); // never granted on its own
        let sup = test_supervisor(dir.path(), &socket);
        let name = sup
            .team_start("host", start_req(Role::Coder, "build the thing"))
            .unwrap();
        // Gate the wait thread's next re-ask (the initial ask is long done): it stays in
        // flight until the stop's cancel arrives.
        log.lock().unwrap().gate_next = true;
        wait_until(10, || log.lock().unwrap().asks.len() >= 2); // the ask is in flight
        let _ = sup.team_stop(&name, false, "host");
        // The wait thread sends its own cancel once the in-flight ask comes back queued.
        wait_until(10, || {
            log.lock()
                .unwrap()
                .cancels
                .iter()
                .filter(|c| c.as_str() == name)
                .count()
                >= 2
        });
        {
            let st = sup.lock();
            assert!(!st.waiting.contains_key(&name));
            let r = st.table.agents.get(&name).unwrap();
            assert_eq!(r.state, AgentState::Stopped);
            assert_eq!(
                r.queued_position, None,
                "the stale ask re-marked the stopped agent as queued"
            );
        }
        // The wait is gone for good: no further asks once its own cancel has landed.
        let asks = log.lock().unwrap().asks.len();
        thread::sleep(Duration::from_millis(300));
        assert_eq!(log.lock().unwrap().asks.len(), asks);
    }

    #[test]
    fn a_refusal_while_queued_ends_the_wait_with_its_reason() {
        let _slot_tests = SLOT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        SLOT_POLL_MS.store(20, Ordering::Relaxed);
        let dir = tempfile::tempdir().unwrap();
        let (log, socket) = fake_hub(dir.path());
        {
            let mut l = log.lock().unwrap();
            l.answers.push_back("queued:1".into());
            l.default = "refused:the kill switch is on".into();
        }
        let sup = test_supervisor(dir.path(), &socket);
        let name = sup
            .team_start("host", start_req(Role::Coder, "build the thing"))
            .unwrap();
        wait_until(10, || {
            sup.lock()
                .table
                .agents
                .get(&name)
                .is_some_and(|r| r.state == AgentState::Failed)
        });
        let st = sup.lock();
        let r = st.table.agents.get(&name).unwrap();
        assert_eq!(r.state, AgentState::Failed);
        assert!(
            r.result
                .as_deref()
                .unwrap_or_default()
                .contains("kill switch"),
            "refusal reason missing from {:?}",
            r.result
        );
        assert_eq!(r.queued_position, None);
        assert!(!st.waiting.contains_key(&name));
        drop(st);
        // The hub's queue entry goes with the wait.
        wait_until(10, || log.lock().unwrap().cancels.contains(&name));
    }

    #[test]
    fn the_supervisor_stays_responsive_while_a_start_waits() {
        let _slot_tests = SLOT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        SLOT_POLL_MS.store(20, Ordering::Relaxed);
        let dir = tempfile::tempdir().unwrap();
        let (log, socket) = fake_hub(dir.path());
        log.lock().unwrap().default = "queued:1".into();
        let sup = test_supervisor(dir.path(), &socket);
        let first = sup
            .team_start("host", start_req(Role::Coder, "first job"))
            .unwrap();
        wait_until(10, || log.lock().unwrap().asks.len() >= 2);
        // Another start, status and logs are all served while the first one waits.
        let second = sup
            .team_start("host", start_req(Role::Coder, "second job"))
            .unwrap();
        let began = Instant::now();
        for _ in 0..50 {
            let agents = sup.status(None).unwrap();
            let positions: Vec<_> = agents
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.get("queued_position").and_then(|p| p.as_u64()))
                .collect();
            assert_eq!(positions, vec![Some(1), Some(1)]);
        }
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "status blocked for {}",
            began.elapsed().as_millis()
        );
        let _ = sup.logs(&first, 10).unwrap();
        let _ = sup.team_stop(&first, false, "host");
        let _ = sup.team_stop(&second, false, "host");
        let cancels = log.lock().unwrap().cancels.clone();
        assert!(cancels.contains(&first) && cancels.contains(&second));
    }
}
