//! A real lab for each test: a temporary user home with the fake harness installed as `claude`
//! (and a fake subscription login), a temporary state dir, a unique lab name, the real
//! `dark-factory` service, container, `df-init` and supervisor.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use df_core::paths::{LabPaths, StatePaths};
use df_core::status::{AgentState, LabStatus};

pub struct Lab {
    pub root: tempfile::TempDir,
    pub name: String,
    pub state: StatePaths,
    pub paths: LabPaths,
    pub home: PathBuf,
}

pub fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_dark-factory")
}

impl Lab {
    pub fn new(test: &str) -> Lab {
        Self::with(test, |_| {})
    }

    /// `setup` may write roles.toml / lab.toml before anything starts.
    pub fn with(test: &str, setup: impl FnOnce(&StatePaths)) -> Lab {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::copy(
            env!("CARGO_BIN_EXE_df-fake-harness"),
            home.join(".local/bin/claude"),
        )
        .unwrap();
        std::fs::write(
            home.join(".claude/.credentials.json"),
            r#"{"claudeAiOauth":{"refreshToken":"test-fake","subscriptionType":"pro"}}"#,
        )
        .unwrap();
        let state = StatePaths::new(root.path().join("state"));
        std::fs::create_dir_all(&state.root).unwrap();
        // Fast supervision for tests. The file keeps the deprecated `max_agents`, which the
        // slot ignores any more, so existing lab.toml files are proven to keep loading.
        std::fs::write(state.lab_toml(), "[sessions]\nhang_secs = 4\nbackoff_initial_secs = 1\nbackoff_cap_secs = 4\nstop_turn_timeout_secs = 10\nstop_grace_secs = 2\n[limits]\nmax_agents = 6\nmin_free_gib = 1\n").unwrap();
        setup(&state);
        let name = format!(
            "t-{}-{}",
            test.replace('_', "-").chars().take(20).collect::<String>(),
            std::process::id() % 100000
        );
        let paths = state.lab(&name);
        Lab {
            root,
            name,
            state,
            paths,
            home,
        }
    }

    pub fn cmd(&self, args: &[&str]) -> Output {
        Command::new(bin())
            .args([
                "--state-dir",
                self.state.root.to_str().unwrap(),
                "--lab",
                &self.name,
            ])
            .args(args)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/bin")
            .env("DF_NO_SYSTEMD", "1")
            .env("DF_NO_DESKTOP_NOTIFY", "1")
            .env("DF_BROKER_DRY_RUN", "1")
            .env("DF_E2E_REMOTE", self.root.path().join("remote.git"))
            .envs(std::env::vars().filter(|(k, _)| k == "DF_ALLOW_NO_CGROUP"))
            .output()
            .unwrap()
    }

    pub fn ok(&self, args: &[&str]) -> String {
        let o = self.cmd(args);
        let out = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(
            o.status.success(),
            "dark-factory {args:?} failed: {}{}",
            out,
            String::from_utf8_lossy(&o.stderr)
        );
        out
    }

    pub fn start(&self) {
        self.ok(&["lab", "start"]);
        self.wait_agent("orchestrator", |a| a == AgentState::Idle, 20);
    }

    pub fn stop(&self) -> String {
        self.ok(&["lab", "stop"])
    }

    pub fn status(&self) -> LabStatus {
        LabStatus::load(&self.paths.status())
            .unwrap()
            .unwrap_or_default()
    }

    pub fn agent_state(&self, name: &str) -> Option<AgentState> {
        self.status().agent(name).map(|a| a.state)
    }

    pub fn wait_agent(
        &self,
        name: &str,
        pred: impl Fn(AgentState) -> bool,
        secs: u64,
    ) -> df_core::status::AgentStatus {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(a) = self.status().agent(name)
                && pred(a.state)
            {
                return a.clone();
            }
            if Instant::now() > end {
                let init = std::fs::read_to_string(self.paths.root().join("run/init.log"))
                    .unwrap_or_default();
                let err = std::fs::read_to_string(self.paths.home(name).join(".df/stderr.log"))
                    .unwrap_or_default();
                panic!(
                    "{name} did not reach the expected state in {secs}s: {:#?}\ninit.log:\n{init}\n{name} stderr:\n{err}",
                    self.status()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn wait_for(&self, what: &str, secs: u64, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !f() {
            if Instant::now() > end {
                panic!("timed out waiting for {what}: {:#?}", self.status());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Sends a chat message from the user to the Orchestrator and waits for its reply.
    pub fn ask(&self, text: &str, secs: u64) -> String {
        let mail = df_hub::mail::Mail::new(&self.paths.dir);
        let before = mail.read("user").len();
        mail.send("user", "orchestrator", text, df_hub::mail::Kind::Chat, None)
            .unwrap();
        let mut reply = String::new();
        self.wait_for(&format!("a reply to {text:?}"), secs, || {
            let all = mail.read("user");
            if all.len() > before {
                reply = all[before].body.clone();
                true
            } else {
                false
            }
        });
        reply
    }

    /// Runs a command inside the lab, as the given agent identity.
    pub fn inside(&self, agent: &str, script: &str) -> (String, String, Option<i32>) {
        let spec = df_sandbox::exec::ExecSpec {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: [
                ("PATH".to_string(), "/opt/df/bin:/usr/bin:/bin".to_string()),
                ("DF_AGENT".to_string(), agent.to_string()),
                ("HOME".to_string(), "/lab".to_string()),
            ]
            .into(),
            cwd: "/lab".into(),
        };
        let p = df_sandbox::exec::ExecProcess::spawn(&self.paths.init_socket(), &spec)
            .expect("exec in the lab");
        let (o, e, exit) = p.wait_output(Duration::from_secs(60));
        let code = match exit {
            Some(df_sandbox::exec::ServerMsg::Exit { code, .. }) => code,
            _ => None,
        };
        (o, e, code)
    }

    /// A host-side CLI call acting as an agent, the way the desktop and the live checks do:
    /// the init socket with a claimed identity, checked against the socket's peer credentials.
    pub fn as_agent(&self, agent: &str, args: &[&str]) -> Output {
        Command::new(bin())
            .args([
                "--state-dir",
                self.state.root.to_str().unwrap(),
                "--lab",
                &self.name,
            ])
            .args(args)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/bin")
            .env("DF_NO_SYSTEMD", "1")
            .env("DF_NO_DESKTOP_NOTIFY", "1")
            .env("DF_INIT_SOCKET", self.paths.init_socket())
            .env("DF_AGENT", agent)
            .output()
            .unwrap()
    }

    /// The host pid of a process the status shows with its pid inside the container.
    pub fn host_pid(&self, ns_pid: i32) -> Option<i32> {
        let init = self.status().init_pid?;
        let ns = std::fs::read_link(format!("/proc/{init}/ns/pid")).ok()?;
        for e in std::fs::read_dir("/proc").ok()?.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else {
                continue;
            };
            if std::fs::read_link(format!("/proc/{pid}/ns/pid"))
                .ok()
                .as_ref()
                != Some(&ns)
            {
                continue;
            }
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
            let nspid = status
                .lines()
                .find(|l| l.starts_with("NSpid:"))
                .unwrap_or("");
            if nspid.split_whitespace().last().and_then(|p| p.parse().ok()) == Some(ns_pid) {
                return Some(pid);
            }
        }
        None
    }

    /// Kills an agent with SIGKILL, from the host.
    pub fn kill_agent(&self, agent: &str) -> i32 {
        let ns = self
            .status()
            .agent(agent)
            .and_then(|a| a.pid)
            .expect("agent pid");
        let host = self.host_pid(ns).expect("host pid of the agent");
        unsafe { libc::kill(host, libc::SIGKILL) };
        ns
    }

    pub fn supervisor_log(&self) -> String {
        std::fs::read_to_string(self.paths.supervisor_log()).unwrap_or_default()
    }

    pub fn launch_argv(&self, agent: &str) -> Vec<String> {
        let v: serde_json::Value = serde_json::from_slice(
            &std::fs::read(self.paths.home(agent).join(".df/launch.json")).unwrap(),
        )
        .unwrap();
        v["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_string())
            .collect()
    }

    pub fn pids_of(pattern: &str) -> Vec<i32> {
        let out = Command::new("pgrep")
            .args(["-f", pattern])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    }

    /// Host pids of processes running inside this lab's container.
    pub fn lab_processes(&self) -> Vec<i32> {
        let needle = format!("--lab\0{}\0", self.name);
        let mut out = Vec::new();
        for e in std::fs::read_dir("/proc").unwrap().flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else {
                continue;
            };
            let Ok(cmd) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
                continue;
            };
            let cmd = String::from_utf8_lossy(&cmd);
            if (cmd.contains("df-init") && cmd.contains(&needle))
                || (cmd.contains(&*self.home.to_string_lossy()))
                || cmd.contains(&*self.paths.dir.to_string_lossy())
            {
                out.push(pid);
            }
        }
        out
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = self.cmd(&["lab", "stop", "--timeout", "30"]);
        if let Ok(cg) = df_sandbox::cgroup::lab_path(&self.paths.cgroup_name()) {
            let _ = df_sandbox::cgroup::remove(&cg);
        }
    }
}

pub fn exists(p: &Path) -> bool {
    p.exists()
}
