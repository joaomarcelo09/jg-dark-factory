use std::time::Instant;

use df_core::roles::Role;
use df_memory::{Caller, Memory, MemoryError, NewEntry, Scope, Source};

fn entry(scope: Scope, source: Source, title: &str, body: &str) -> NewEntry {
    NewEntry {
        scope,
        shared: false,
        source,
        title: title.into(),
        body: body.into(),
        links: vec![],
    }
}

fn worker() -> Caller {
    Caller {
        agent: "coder-1".into(),
        role: Role::Coder,
        project: Some("widgets".into()),
    }
}

// ---------------------------------------------------------------- role scopes

#[test]
fn role_scopes_orchestrator_shares_and_coordinators_stay_in_their_project() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("memory.db");
    let o = Caller::orchestrator();
    let fact = {
        let m = Memory::open(&db).unwrap();
        let id = m
            .add(
                &o,
                entry(
                    Scope::Lab,
                    Source::User,
                    "repository",
                    "The user's repository is acme/widgets.",
                ),
            )
            .unwrap();
        let private = m
            .add(
                &o,
                entry(
                    Scope::Lab,
                    Source::User,
                    "private",
                    "The user prefers mornings.",
                ),
            )
            .unwrap();
        let mut shared = entry(
            Scope::Lab,
            Source::User,
            "style",
            "The user wants small pull requests and English commit messages.",
        );
        shared.shared = true;
        m.add(&o, shared).unwrap();
        m.add(
            &Caller::coordinator("widgets"),
            entry(
                Scope::Project("widgets".into()),
                Source::Decision,
                "db",
                "widgets uses SQLite for storage.",
            ),
        )
        .unwrap();
        m.add(
            &Caller::coordinator("gadgets"),
            entry(
                Scope::Project("gadgets".into()),
                Source::Decision,
                "db",
                "gadgets uses Postgres for storage.",
            ),
        )
        .unwrap();
        assert!(private > id);
        id
    };
    // Reopened (as after a handover, Stop or reboot): the fact is still there.
    let m = Memory::open(&db).unwrap();
    assert!(
        m.search(&o, "repository", 3, false)
            .unwrap()
            .iter()
            .any(|e| e.id == fact)
    );
    let c = Caller::coordinator("widgets");
    let found = m.search(&c, "small pull requests", 5, false).unwrap();
    assert_eq!(found.len(), 1, "shared lab entry visible to the team");
    assert!(
        m.search(&c, "mornings", 5, false).unwrap().is_empty(),
        "unshared lab entry hidden"
    );
    assert!(
        m.search(&c, "Postgres", 5, false).unwrap().is_empty(),
        "other project's scope hidden"
    );
    assert_eq!(m.search(&c, "storage", 5, false).unwrap().len(), 1);
    let err = m
        .add(
            &c,
            entry(Scope::Project("gadgets".into()), Source::Task, "", "sneaky"),
        )
        .unwrap_err();
    assert!(matches!(err, MemoryError::Denied(_)), "{err}");
    let err = m
        .add(&c, entry(Scope::Lab, Source::Task, "", "sneaky"))
        .unwrap_err();
    assert!(err.to_string().contains("ask the Orchestrator"));
    let mut s = entry(Scope::Lab, Source::Decision, "", "x");
    s.shared = true;
    assert!(m.add(&c, s).is_err(), "only the Orchestrator shares");
    // The Orchestrator sees everything.
    assert_eq!(m.search(&o, "storage", 5, false).unwrap().len(), 2);
}

#[test]
fn role_scopes_workers_are_refused() {
    let m = Memory::open_in_memory().unwrap();
    m.add(
        &Caller::orchestrator(),
        entry(Scope::Lab, Source::User, "", "anything"),
    )
    .unwrap();
    for role in [
        Role::Coder,
        Role::Tester,
        Role::Reviewer,
        Role::GitCoder,
        Role::WakeUp,
    ] {
        let w = Caller { role, ..worker() };
        let err = m.search(&w, "anything", 3, false).unwrap_err();
        assert!(
            err.to_string().contains("no memory access") && err.to_string().contains("brief"),
            "{role}: {err}"
        );
        assert!(
            m.add(
                &w,
                entry(Scope::Project("widgets".into()), Source::Task, "", "x")
            )
            .is_err()
        );
        assert!(m.get(&w, 1).is_err());
    }
}

// ---------------------------------------------------------------- search

fn corpus(m: &mut Memory, n: usize) {
    let o = Caller::orchestrator();
    let words = [
        "build", "cache", "review", "deploy", "worktree", "branch", "release", "parser", "lint",
        "fixture", "harness", "schema",
    ];
    let mut batch = Vec::with_capacity(n);
    for i in 0..n {
        let a = words[i % words.len()];
        let b = words[(i * 7 + 3) % words.len()];
        batch.push(entry(
            if i % 3 == 0 { Scope::Project(format!("p{}", i % 17)) } else { Scope::Lab },
            Source::ALL[i % Source::ALL.len()],
            &format!("note {i}"),
            &format!("Entry {i} about the {a} and the {b}; ticket T-{i:05} touched src/module_{}.rs line {}.", i % 97, i % 400),
        ));
    }
    m.add_many(&o, batch).unwrap();
}

#[test]
fn search_finds_exact_names_ids_and_error_messages_in_the_top_3() {
    let mut m = Memory::open_in_memory().unwrap();
    corpus(&mut m, 2_000);
    let o = Caller::orchestrator();
    let repo = m
        .add(
            &o,
            entry(
                Scope::Lab,
                Source::User,
                "repository",
                "Ship to acme/widgets-blue, not acme/widgets-red.",
            ),
        )
        .unwrap();
    m.add(
        &o,
        entry(
            Scope::Lab,
            Source::User,
            "other",
            "acme/widgets-red is the old fork.",
        ),
    )
    .unwrap();
    let id = m
        .add(
            &o,
            entry(
                Scope::Lab,
                Source::Ci,
                "flake",
                "Run 8f3a2c1d failed on the cache job.",
            ),
        )
        .unwrap();
    let err = m.add(&o, entry(Scope::Lab, Source::Ci, "E0425", "error[E0425]: cannot find value `cfg` in this scope (fixed by importing config::cfg)")).unwrap();
    for (q, want) in [
        ("acme/widgets-blue", repo),
        ("8f3a2c1d", id),
        ("cannot find value `cfg` in this scope", err),
        ("E0425", err),
    ] {
        let got: Vec<i64> = m
            .search(&o, q, 3, false)
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert!(got.contains(&want), "{q}: {got:?}");
    }
    assert_eq!(
        m.search(&o, "acme/widgets-blue", 3, false).unwrap()[0].id,
        repo
    );
}

#[test]
fn search_over_10000_entries_is_under_200ms() {
    let dir = tempfile::tempdir().unwrap();
    let mut m = Memory::open(&dir.path().join("memory.db")).unwrap();
    corpus(&mut m, 10_000);
    assert_eq!(m.count().unwrap(), 10_000);
    let o = Caller::orchestrator();
    let c = Caller::coordinator("p3");
    for (who, q) in [
        (&o, "worktree branch"),
        (&o, "T-04242"),
        (&c, "release fixture"),
        (&o, "src/module_42.rs"),
    ] {
        let t = Instant::now();
        let r = m.search(who, q, 10, false).unwrap();
        let ms = t.elapsed().as_millis();
        assert!(!r.is_empty(), "{q}");
        assert!(ms < 200, "{q} took {ms} ms");
    }
}

#[test]
fn search_falls_back_to_any_word() {
    let m = Memory::open_in_memory().unwrap();
    let o = Caller::orchestrator();
    let id = m
        .add(
            &o,
            entry(
                Scope::Lab,
                Source::Decision,
                "",
                "We chose SQLite for the lab memory.",
            ),
        )
        .unwrap();
    assert_eq!(m.search(&o, "SQLite postgres", 3, false).unwrap()[0].id, id);
}

// ---------------------------------------------------------------- offline

#[test]
fn offline_memory_has_no_network_dependency() {
    // The crate links no HTTP client and needs no service: it is one SQLite file.
    let manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
    // Names are assembled so the repository-wide "no HTTP client" grep stays meaningful.
    let http_clients = [["req", "west"].concat(), ["u", "req"].concat()];
    for banned in http_clients
        .iter()
        .map(String::as_str)
        .chain(["hyper", "tokio", "sqlite-vec"])
    {
        assert!(
            !manifest.contains(banned),
            "{banned} in df-memory dependencies"
        );
    }
}

#[test]
fn offline_memory_works_in_a_namespace_without_network() {
    if std::env::var_os("DF_OFFLINE_INNER").is_some() {
        return;
    }
    // Re-run the inner test in a fresh network namespace that has no interfaces up at all.
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new("unshare")
        .args(["-rn", "--"])
        .arg(&exe)
        .args(["offline_inner", "--exact", "--ignored", "--nocapture"])
        .env("DF_OFFLINE_INNER", "1")
        .output();
    let Ok(out) = out else {
        eprintln!("skipped: unshare(1) not available");
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("1 passed"),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
#[ignore = "runs inside offline_memory_works_in_a_namespace_without_network"]
fn offline_inner() {
    let routes = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
    assert!(routes.lines().count() <= 1, "network present: {routes}");
    assert!(
        std::net::TcpStream::connect("1.1.1.1:443").is_err(),
        "direct network reachable"
    );
    let dir = tempfile::tempdir().unwrap();
    let m = Memory::open(&dir.path().join("memory.db")).unwrap();
    let o = Caller::orchestrator();
    let id = m
        .add(
            &o,
            entry(Scope::Lab, Source::User, "", "offline acme/widgets-blue"),
        )
        .unwrap();
    assert_eq!(
        m.search(&o, "acme/widgets-blue", 3, false).unwrap()[0].id,
        id
    );
}

// ---------------------------------------------------------------- hygiene

#[test]
fn hygiene_redacts_supersedes_dedups_limits_and_rebuilds() {
    let m = Memory::open_in_memory().unwrap();
    let o = Caller::orchestrator();
    let secret = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";
    let id = m
        .add(
            &o,
            entry(
                Scope::Lab,
                Source::User,
                "token",
                &format!("The deploy token is {secret}."),
            ),
        )
        .unwrap();
    let e = m.get(&o, id).unwrap();
    assert!(
        !e.body.contains(secret) && e.body.contains("[REDACTED]"),
        "{}",
        e.body
    );
    assert!(m.search(&o, secret, 3, false).unwrap().is_empty());

    let old = m
        .add(
            &o,
            entry(
                Scope::Lab,
                Source::Decision,
                "db",
                "Use MySQL for the store.",
            ),
        )
        .unwrap();
    let new = m
        .add(
            &o,
            entry(
                Scope::Lab,
                Source::Decision,
                "db",
                "Use SQLite for the store.",
            ),
        )
        .unwrap();
    m.supersede(&o, old, new).unwrap();
    let ids: Vec<i64> = m
        .search(&o, "store", 5, false)
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(ids, vec![new], "superseded entry returned by default");
    assert!(
        m.search(&o, "store", 5, true)
            .unwrap()
            .iter()
            .any(|e| e.id == old)
    );

    let mut dup = entry(
        Scope::Lab,
        Source::Decision,
        "db",
        "use  sqlite FOR the store.",
    );
    dup.links = vec!["specs/abc.md".into()];
    assert_eq!(m.add(&o, dup).unwrap(), new, "duplicate merged");
    assert_eq!(
        m.get(&o, new).unwrap().links,
        vec!["specs/abc.md".to_string()]
    );

    let big = "x".repeat(df_memory::MAX_BODY + 1);
    assert!(
        m.add(&o, entry(Scope::Lab, Source::Task, "", &big))
            .unwrap_err()
            .to_string()
            .contains("limit")
    );

    let before: Vec<i64> = m
        .search(&o, "store sqlite", 10, true)
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    m.rebuild_index().unwrap();
    let after: Vec<i64> = m
        .search(&o, "store sqlite", 10, true)
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(before, after);

    m.edit(&o, new, "db", "Use SQLite in WAL mode for the store.")
        .unwrap();
    assert_eq!(m.search(&o, "WAL", 3, false).unwrap()[0].id, new);
    m.forget(&o, new).unwrap();
    assert!(m.search(&o, "WAL", 3, false).unwrap().is_empty());
}

#[test]
fn hygiene_brief_is_short_and_prioritizes_the_user() {
    let mut m = Memory::open_in_memory().unwrap();
    corpus(&mut m, 300);
    let o = Caller::orchestrator();
    m.add(
        &o,
        entry(
            Scope::Lab,
            Source::User,
            "repository",
            "The user's repository is acme/widgets.",
        ),
    )
    .unwrap();
    let b = m.brief(&o, 200).unwrap();
    assert!(b.len() <= 800, "{} chars", b.len());
    assert!(b.lines().nth(1).unwrap().contains("acme/widgets"), "{b}");
}
