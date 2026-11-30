//! Each agent has its own durable home: `/lab/home/<agent>` holds its session store and links its
//! harness login read-only, and it survives Stop and a crash.

mod common;

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use df_harness::{HarnessId, LabProfile, Launch, Role, adapter};
use df_sandbox::config::Bind;

fn launch(agent: &str) -> Launch {
    Launch {
        role: Role::Orchestrator,
        agent: agent.into(),
        program: "/opt/df/harness/claude-code/claude".into(),
        model: "sonnet".into(),
        effort: None,
        home: PathBuf::from("/lab/home").join(agent),
        cwd: "/lab".into(),
        system_prompt: "x".into(),
        max_turns: None,
    }
}

#[test]
fn agent_home_is_durable_and_links_the_login_read_only() {
    let lab = common::TestLab::new("homes");
    // A fake user login file, staged read-only into the container.
    let user = tempfile::tempdir().unwrap();
    let cred = user.path().join(".claude/.credentials.json");
    fs::create_dir_all(cred.parent().unwrap()).unwrap();
    fs::write(&cred, "{\"claudeAiOauth\":{}}").unwrap();
    let h = adapter(HarnessId::ClaudeCode);
    let stage = df_sandbox::home::login_stage(h.as_ref());
    let binds = vec![Bind::ro(&cred, stage.join(".claude/.credentials.json"))];
    df_sandbox::home::prepare(
        &lab.paths.homes(),
        h.as_ref(),
        &LabProfile::builtin(),
        &launch("orchestrator"),
        &stage,
    )
    .unwrap();
    let mut c = lab.start(binds.clone());
    let home = "/lab/home/orchestrator";
    let (out, err, code) = lab.sh(&format!(
        "cat {home}/.claude/.credentials.json; echo; (echo x > {home}/.claude/.credentials.json) 2>/dev/null || echo login-ro; \
         mkdir -p {home}/.claude/projects/p && echo turn1 > {home}/.claude/projects/p/s.jsonl && echo saved; \
         test -f {home}/.claude/settings.json && echo rendered"
    ));
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "{\"claudeAiOauth\":{}}\nlogin-ro\nsaved\nrendered\n");
    assert_eq!(
        fs::read_to_string(&cred).unwrap(),
        "{\"claudeAiOauth\":{}}",
        "user login modified"
    );
    // Stop, then a crash: the session store survives; re-preparing keeps it.
    c.stop(Duration::from_secs(1));
    let c2 = lab.start(binds.clone());
    // SAFETY: killing the init we started.
    unsafe { libc::kill(c2.init_pid, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(200));
    std::mem::forget(c2);
    df_sandbox::home::prepare(
        &lab.paths.homes(),
        h.as_ref(),
        &LabProfile::builtin(),
        &launch("orchestrator"),
        &stage,
    )
    .unwrap();
    let mut c3 = lab.start(binds);
    let (out, _, _) = lab.sh(&format!(
        "cat {home}/.claude/projects/p/s.jsonl; stat -c %a {home}"
    ));
    assert_eq!(out, "turn1\n700\n");
    c3.stop(Duration::from_secs(1));
}

#[test]
fn agent_home_each_agent_has_its_own() {
    let lab = common::TestLab::new("own");
    let profile = LabProfile::builtin();
    for (agent, harness) in [
        ("coordinator-toy", HarnessId::OpenCode),
        ("coder-1", HarnessId::Codex),
        ("tester-1", HarnessId::Agy),
    ] {
        let h = adapter(harness);
        let mut l = launch(agent);
        l.role = Role::Coder;
        // OpenCode's login store doubles as a writable per-agent db. It is copied in once (the
        // host stages a credentials-only snapshot); an existing copy is never overwritten.
        let home_db = lab
            .paths
            .home(agent)
            .join(".local/share/opencode/opencode.db");
        if h.login_files().iter().any(|f| f.copy) {
            fs::create_dir_all(home_db.parent().unwrap()).unwrap();
            fs::write(&home_db, "the agent own db").unwrap();
        }
        let home = df_sandbox::home::prepare(
            &lab.paths.homes(),
            h.as_ref(),
            &profile,
            &l,
            &df_sandbox::home::login_stage(h.as_ref()),
        )
        .unwrap();
        assert_eq!(home, lab.paths.home(agent));
        for lf in h.login_files() {
            let link = home.join(&lf.home_rel);
            if lf.copy {
                assert!(
                    fs::symlink_metadata(&link).unwrap().file_type().is_file(),
                    "{}: a copied login store must be a file",
                    link.display()
                );
                assert_eq!(
                    fs::read_to_string(&link).unwrap(),
                    "the agent own db",
                    "a copied login store is the agent's own; re-prepare must keep it"
                );
                continue;
            }
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "{}",
                link.display()
            );
            assert!(fs::read_link(&link).unwrap().starts_with("/opt/df/login"));
        }
    }
}
