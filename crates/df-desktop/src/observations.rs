//! The single derived-state selector over `LabStatus::agents`.
//!
//! Every counter, team badge, worker list and the team sort order comes from [`derive`], so the
//! header, the cards and the archive can never disagree.

use std::collections::BTreeMap;

use df_core::roles::Role;
use df_core::status::{AgentState, AgentStatus};

/// What a worker's state means in the observations column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The worker needs review: failed or hung.
    Attention,
    /// The worker is alive: starting, idle, working, restarting or backing off.
    Active,
    /// The worker is finished and belongs in the archive: done or stopped.
    Archive,
}

/// The state mapping, defined once for the whole observations view.
pub fn kind(state: AgentState) -> Kind {
    match state {
        AgentState::Failed | AgentState::Hung => Kind::Attention,
        AgentState::Starting
        | AgentState::Idle
        | AgentState::Working
        | AgentState::Restarting
        | AgentState::Backoff => Kind::Active,
        AgentState::Done | AgentState::Stopped => Kind::Archive,
    }
}

/// The counting rule: the orchestrator and the coordinators lead the lab, they are not workers.
pub fn is_worker(role: Role) -> bool {
    !role.is_leading()
}

/// A team's badge; the first matching rule wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamBadge {
    /// At least one worker needs attention; the count is every failed or hung worker.
    Attention(usize),
    /// No attention needed, but at least one worker is active.
    Working,
    /// No attention and no active workers: everything is in the archive.
    Inactive,
}

impl TeamBadge {
    /// The badge text as the card shows it.
    pub fn label(self) -> String {
        match self {
            TeamBadge::Attention(n) => format!("{n} Requires Attention"),
            TeamBadge::Working => "Working".into(),
            TeamBadge::Inactive => "All Inactive".into(),
        }
    }

    /// The team sort rank: attention first, then working, then inactive.
    fn rank(self) -> u8 {
        match self {
            TeamBadge::Attention(_) => 0,
            TeamBadge::Working => 1,
            TeamBadge::Inactive => 2,
        }
    }
}

/// One team's workers, in `status.agents` order.
#[derive(Debug)]
pub struct Team<'a> {
    pub name: String,
    /// The role when every worker on the team shares it; mixed teams have none.
    pub role: Option<Role>,
    /// Workers in an active state (the spec's `working` list).
    pub working: Vec<&'a AgentStatus>,
    /// Workers that need attention: failed or hung.
    pub failed: Vec<&'a AgentStatus>,
    /// Done and stopped workers.
    pub archive: Vec<&'a AgentStatus>,
    pub done_count: usize,
    pub stopped_count: usize,
    pub badge: TeamBadge,
}

/// The observations column, derived once from the lab status.
#[derive(Debug, Default)]
pub struct Observations<'a> {
    /// Active workers in every team.
    pub active_count: usize,
    /// Workers that need attention in every team.
    pub failed_count: usize,
    /// Teams sorted: attention first, then working, then inactive; alphabetical within each group.
    pub teams: Vec<Team<'a>>,
}

/// The single selector: every counter, badge, list and the team sort order comes from here.
///
/// Only workers are counted; the orchestrator and coordinators are left out of every count and
/// list. A worker without a team belongs to the `lab` team.
pub fn derive(agents: &[AgentStatus]) -> Observations<'_> {
    let mut by_team: BTreeMap<String, Vec<&AgentStatus>> = BTreeMap::new();
    for a in agents.iter().filter(|a| is_worker(a.role)) {
        by_team
            .entry(a.team.clone().unwrap_or_else(|| "lab".into()))
            .or_default()
            .push(a);
    }

    let mut observations = Observations::default();
    for (name, agents) in by_team {
        let role = match agents.first() {
            Some(first) if agents.iter().all(|a| a.role == first.role) => Some(first.role),
            _ => None,
        };
        let mut team = Team {
            name,
            role,
            working: Vec::new(),
            failed: Vec::new(),
            archive: Vec::new(),
            done_count: 0,
            stopped_count: 0,
            badge: TeamBadge::Inactive,
        };
        for a in agents {
            match kind(a.state) {
                Kind::Attention => team.failed.push(a),
                Kind::Active => team.working.push(a),
                Kind::Archive => {
                    team.archive.push(a);
                    if a.state == AgentState::Done {
                        team.done_count += 1;
                    } else {
                        team.stopped_count += 1;
                    }
                }
            }
        }
        team.badge = if !team.failed.is_empty() {
            TeamBadge::Attention(team.failed.len())
        } else if !team.working.is_empty() {
            TeamBadge::Working
        } else {
            TeamBadge::Inactive
        };
        observations.active_count += team.working.len();
        observations.failed_count += team.failed.len();
        observations.teams.push(team);
    }

    observations.teams.sort_by(|a, b| {
        a.badge
            .rank()
            .cmp(&b.badge.rank())
            .then_with(|| a.name.cmp(&b.name))
    });
    observations
}

#[cfg(test)]
mod tests {
    use super::*;
    use df_core::roles::HarnessId;

    fn agent(name: &str, role: Role, team: Option<&str>, state: AgentState) -> AgentStatus {
        AgentStatus {
            name: name.into(),
            role,
            team: team.map(Into::into),
            project: None,
            harness: HarnessId::ClaudeCode,
            model: "sonnet".into(),
            effort: None,
            pid: None,
            state,
            queued_position: None,
            session_id: None,
            turn_started: None,
            last_event: None,
            restarts: 0,
            started_by: None,
            cwd: None,
            warnings: Vec::new(),
        }
    }

    fn names<'a>(workers: &[&'a AgentStatus]) -> Vec<&'a str> {
        workers.iter().map(|a| a.name.as_str()).collect()
    }

    fn team_names<'a>(observations: &'a Observations<'a>) -> Vec<&'a str> {
        observations.teams.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn every_state_maps_to_exactly_one_bucket() {
        for state in [AgentState::Failed, AgentState::Hung] {
            assert_eq!(kind(state), Kind::Attention);
        }
        for state in [
            AgentState::Starting,
            AgentState::Idle,
            AgentState::Working,
            AgentState::Restarting,
            AgentState::Backoff,
        ] {
            assert_eq!(kind(state), Kind::Active);
        }
        for state in [AgentState::Done, AgentState::Stopped] {
            assert_eq!(kind(state), Kind::Archive);
        }
    }

    #[test]
    fn counts_and_lists_exclude_the_orchestrator_and_coordinators() {
        let agents = vec![
            agent(
                "orchestrator",
                Role::Orchestrator,
                None,
                AgentState::Working,
            ),
            agent(
                "coordinator-main",
                Role::Coordinator,
                Some("main"),
                AgentState::Failed,
            ),
            agent("coder-1", Role::Coder, Some("main"), AgentState::Working),
            agent(
                "reviewer-2",
                Role::Reviewer,
                Some("main"),
                AgentState::Failed,
            ),
            agent("tester-3", Role::Tester, Some("main"), AgentState::Hung),
            agent(
                "git-coder-4",
                Role::GitCoder,
                Some("other"),
                AgentState::Idle,
            ),
            agent("wake-up-5", Role::WakeUp, None, AgentState::Done),
            agent("coder-6", Role::Coder, Some("other"), AgentState::Stopped),
        ];

        let observations = derive(&agents);
        assert_eq!(observations.active_count, 2, "coder-1 and git-coder-4");
        assert_eq!(
            observations.failed_count, 2,
            "reviewer-2 (failed) and tester-3 (hung)"
        );
        assert_eq!(team_names(&observations), ["main", "other", "lab"]);

        let main = &observations.teams[0];
        assert_eq!(names(&main.working), ["coder-1"]);
        assert_eq!(names(&main.failed), ["reviewer-2", "tester-3"]);
        assert!(main.archive.is_empty());
        assert_eq!(main.badge, TeamBadge::Attention(2));
        assert_eq!(main.role, None, "main mixes coder, reviewer and tester");

        let other = &observations.teams[1];
        assert_eq!(names(&other.working), ["git-coder-4"]);
        assert!(other.failed.is_empty());
        assert_eq!(names(&other.archive), ["coder-6"]);
        assert_eq!(other.done_count, 0);
        assert_eq!(other.stopped_count, 1);
        assert_eq!(other.badge, TeamBadge::Working);
        assert_eq!(other.role, None, "other mixes git-coder and coder");

        // No team means the lab; the orchestrator itself never lands there.
        let lab = &observations.teams[2];
        assert!(lab.working.is_empty());
        assert!(lab.failed.is_empty());
        assert_eq!(names(&lab.archive), ["wake-up-5"]);
        assert_eq!(lab.done_count, 1);
        assert_eq!(lab.stopped_count, 0);
        assert_eq!(lab.badge, TeamBadge::Inactive);
        assert_eq!(
            lab.role,
            Some(Role::WakeUp),
            "a one-role team shows its role"
        );

        let listed: Vec<&str> = observations
            .teams
            .iter()
            .flat_map(|t| t.working.iter().chain(&t.failed).chain(&t.archive))
            .map(|a| a.name.as_str())
            .collect();
        for leader in ["orchestrator", "coordinator-main"] {
            assert!(!listed.contains(&leader), "{leader} leaked into {listed:?}");
        }
    }

    #[test]
    fn badge_rules_are_attention_then_working_then_inactive() {
        let agents = [
            agent("a", Role::Coder, Some("mixed"), AgentState::Working),
            agent("b", Role::Coder, Some("mixed"), AgentState::Failed),
            agent("c", Role::Coder, Some("working"), AgentState::Idle),
            agent("d", Role::Coder, Some("working"), AgentState::Done),
            agent("e", Role::Coder, Some("inactive"), AgentState::Done),
            agent("f", Role::Coder, Some("inactive"), AgentState::Stopped),
        ];
        let observations = derive(&agents);

        assert_eq!(team_names(&observations), ["mixed", "working", "inactive"]);
        assert_eq!(
            observations.teams[0].badge,
            TeamBadge::Attention(1),
            "a failed worker beats the active one"
        );
        assert_eq!(observations.teams[1].badge, TeamBadge::Working);
        assert_eq!(observations.teams[2].badge, TeamBadge::Inactive);

        assert_eq!(
            TeamBadge::Attention(3).label(),
            "3 Requires Attention".to_string()
        );
        assert_eq!(TeamBadge::Working.label(), "Working".to_string());
        assert_eq!(TeamBadge::Inactive.label(), "All Inactive".to_string());
    }

    #[test]
    fn teams_sort_by_group_then_alphabetically() {
        let agents = [
            agent("a", Role::Coder, Some("zeta"), AgentState::Failed),
            agent("b", Role::Coder, Some("alpha"), AgentState::Hung),
            agent("c", Role::Coder, Some("bravo"), AgentState::Working),
            agent("d", Role::Coder, Some("yankee"), AgentState::Idle),
            agent("e", Role::Coder, Some("charlie"), AgentState::Done),
            agent("f", Role::Coder, Some("xray"), AgentState::Stopped),
        ];
        let observations = derive(&agents);

        assert_eq!(
            team_names(&observations),
            ["alpha", "zeta", "bravo", "yankee", "charlie", "xray"]
        );
    }

    #[test]
    fn no_workers_means_no_counts_and_no_teams() {
        let agents = [
            agent(
                "orchestrator",
                Role::Orchestrator,
                None,
                AgentState::Working,
            ),
            agent(
                "coordinator-main",
                Role::Coordinator,
                Some("main"),
                AgentState::Failed,
            ),
        ];
        let observations = derive(&agents);
        assert_eq!(observations.active_count, 0);
        assert_eq!(observations.failed_count, 0);
        assert!(observations.teams.is_empty());
    }
}
