//! Spec history per project: versions, legacy migration, lint, request channel, paths, listing.

use std::path::{Path, PathBuf};
use std::process::Command;

use df_cli::host::project::{add, add_version, format_project_list, handle_spec_request};
use df_core::model::{Board, Project};
use df_core::paths::LabPaths;
use df_hub::mail::Mail;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
}

fn fake_remote(root: &Path) -> String {
    let dir = root.join("remote");
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "--quiet"]);
    std::fs::write(dir.join("README.md"), "hi\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "init"]);
    dir.to_string_lossy().into_owned()
}

fn spec_text(goal: &str) -> String {
    format!(
        "# Demo\n\n## Goal\n{goal}\n\n## Scope\n- Do it.\n\n## Out of scope\nNothing else.\n\n## Acceptance criteria\n- It works: `cargo test`\n\n## Constraints\n- None.\n"
    )
}

/// A lab with project `demo` registered from spec 1 (local clone, no network).
fn setup(root: &Path) -> LabPaths {
    let dir = root.join("lab");
    std::fs::create_dir_all(dir.join("specs")).unwrap();
    let lab = LabPaths {
        dir,
        name: "t".into(),
    };
    let remote = fake_remote(root);
    let first = root.join("first.md");
    std::fs::write(&first, spec_text("First goal.")).unwrap();
    add(&lab, "demo", "owner/demo", &first, Some(&remote)).unwrap();
    lab
}

fn write_spec(lab: &LabPaths, file: &str, text: &str) -> PathBuf {
    let p = lab.specs().join(file);
    std::fs::write(&p, text).unwrap();
    p
}

#[test]
fn spec_history_add_version() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = setup(tmp.path());
    let before = Board::load(&lab.board()).unwrap();
    let v1 = before.get("demo").unwrap().specs[0].clone();
    assert_eq!(v1.version, 1);

    let p = write_spec(&lab, "next.md", &spec_text("Second goal."));
    let v2 = add_version(&lab, "demo", &p).unwrap();
    assert_eq!(v2.version, 2);

    let board = Board::load(&lab.board()).unwrap();
    let proj = board.get("demo").unwrap();
    assert_eq!(proj.specs.len(), 2);
    assert_eq!(proj.specs[0], v1);
    assert_eq!(proj.specs[1], v2);
    assert_eq!(proj.current_spec_version(), 2);
    assert_eq!(proj.spec_sha256, v2.sha256);
    // Both frozen files are still readable.
    assert!(lab.specs().join(format!("{}.md", v1.sha256)).exists());
    assert!(lab.specs().join(format!("{}.md", v2.sha256)).exists());
    let mails = Mail::new(&lab.dir).read("orchestrator");
    assert!(mails.iter().any(|m| m.body.contains("Spec version 2")));
}

#[test]
fn spec_history_migrates_legacy() {
    let legacy = serde_json::json!({"projects": [{
        "name": "old", "repo": "owner/old", "spec_sha256": "abc",
        "state": "in_progress", "queued": "2026-01-01T00:00:00Z", "merged_prs": [1]
    }]});
    let board: Board = serde_json::from_value(legacy).unwrap();
    let p = board.get("old").unwrap();
    assert_eq!(p.specs.len(), 1);
    assert_eq!(p.specs[0].version, 1);
    assert_eq!(p.specs[0].sha256, "abc");
    assert_eq!(p.specs[0].created, "2026-01-01T00:00:00Z");
    assert_eq!(p.current_spec_version(), 1);
    // It round-trips with the history written out.
    let again: Project = serde_json::from_value(serde_json::to_value(p).unwrap()).unwrap();
    assert_eq!(&again, p);

    // And adding a version to a legacy project works.
    let tmp = tempfile::tempdir().unwrap();
    let lab = setup(tmp.path());
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(lab.board()).unwrap()).unwrap();
    value["projects"][0]
        .as_object_mut()
        .unwrap()
        .remove("specs");
    std::fs::write(lab.board(), serde_json::to_vec(&value).unwrap()).unwrap();
    let p = write_spec(&lab, "next.md", &spec_text("Second goal."));
    assert_eq!(add_version(&lab, "demo", &p).unwrap().version, 2);
}

#[test]
fn spec_history_rejects_bad_lint() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = setup(tmp.path());
    let before = std::fs::read(lab.board()).unwrap();
    let p = write_spec(&lab, "bad.md", "# Bad\n\n## Goal\nOnly a goal.\n");
    let err = add_version(&lab, "demo", &p).unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(std::fs::read(lab.board()).unwrap(), before);
    // Unknown project is rejected too.
    let ok = write_spec(&lab, "ok.md", &spec_text("Fine."));
    assert!(add_version(&lab, "ghost", &ok).is_err());
    assert_eq!(std::fs::read(lab.board()).unwrap(), before);
}

#[test]
fn spec_history_request_from_orchestrator() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = setup(tmp.path());
    let p = write_spec(&lab, "next.md", &spec_text("Second goal."));
    let v = handle_spec_request(&lab, "demo", &p.to_string_lossy()).unwrap();
    assert_eq!(v.version, 2);
    let mails = Mail::new(&lab.dir).read("orchestrator");
    assert!(
        mails
            .iter()
            .any(|m| m.body.contains("Spec version 2") && m.body.contains(&v.sha256))
    );

    assert!(mails.iter().all(|m| m.from == "lab"), "{mails:?}");

    // A failure is the reply only: no mail arrives later to be taken for a new failure.
    let before = Mail::new(&lab.dir).read("orchestrator").len();
    let err = handle_spec_request(&lab, "demo", "/etc/passwd").unwrap_err();
    assert!(err.contains("/lab/spec-drafts"), "{err}");
    assert_eq!(Mail::new(&lab.dir).read("orchestrator").len(), before);

    // A draft is named the way the Orchestrator sees it: a bare name or its /lab path.
    std::fs::create_dir_all(lab.spec_drafts()).unwrap();
    std::fs::write(lab.spec_drafts().join("third.md"), spec_text("Third goal.")).unwrap();
    assert_eq!(
        handle_spec_request(&lab, "demo", "third.md")
            .unwrap()
            .version,
        3
    );
    std::fs::write(
        lab.spec_drafts().join("fourth.md"),
        spec_text("Fourth goal."),
    )
    .unwrap();
    let v4 = handle_spec_request(&lab, "demo", "/lab/spec-drafts/fourth.md").unwrap();
    assert_eq!(v4.version, 4);
    // An already frozen spec can be made current again by its /lab/specs path.
    let again = handle_spec_request(&lab, "demo", &format!("/lab/specs/{}.md", v.sha256)).unwrap();
    assert_eq!((again.version, again.sha256), (5, v.sha256.clone()));
    assert!(handle_spec_request(&lab, "demo", "/lab/spec-drafts/../../etc/passwd").is_err());

    // The wire form and the caller check.
    let req = df_init::proto::InitRequest::SpecRequest {
        project: "demo".into(),
        spec: "/lab/specs/x.md".into(),
    };
    let v = serde_json::to_value(&req).unwrap();
    assert_eq!(v["op"], "spec_request");
    assert_eq!(
        serde_json::from_value::<df_init::proto::InitRequest>(v).unwrap(),
        req
    );
    let paths = df_init::InitPaths {
        lab: tmp.path().join("lab2"),
        hub_socket: tmp.path().join("no-hub.sock"),
        harness_dir: tmp.path().join("harness"),
        login_dir: tmp.path().join("login"),
        profile_dir: tmp.path().join("profile"),
    };
    let sup = df_init::Supervisor::new(paths);
    let reply = df_init::server::handle(&sup, "coordinator-ghost", req);
    assert!(!reply.ok);
    let err = reply.error.unwrap_or_default();
    assert!(err.contains("cannot add a spec version"), "{err}");
}

#[test]
fn spec_history_rejects_bad_path() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = setup(tmp.path());
    let before = std::fs::read(lab.board()).unwrap();
    let outside = tmp.path().join("outside.md");
    std::fs::write(&outside, spec_text("Outside.")).unwrap();
    let dotdot = lab.specs().join("../../outside.md");
    std::fs::write(lab.specs().join("inside.md"), spec_text("Inside.")).unwrap();
    let dotdot_inside = lab.specs().join("sub/../inside.md");
    for p in [outside.clone(), dotdot, dotdot_inside] {
        assert!(add_version(&lab, "demo", &p).is_err(), "{}", p.display());
    }
    // A symlink under specs pointing outside is rejected as well.
    let link = lab.specs().join("link.md");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert!(add_version(&lab, "demo", &link).is_err());
    assert_eq!(std::fs::read(lab.board()).unwrap(), before);
}

#[test]
fn project_list_shows_version() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = setup(tmp.path());
    let board = Board::load(&lab.board()).unwrap();
    let out = format_project_list(&board);
    assert!(out.contains("demo") && out.contains("v1"), "{out}");
    let p = write_spec(&lab, "next.md", &spec_text("Second goal."));
    add_version(&lab, "demo", &p).unwrap();
    let board = Board::load(&lab.board()).unwrap();
    let out = format_project_list(&board);
    assert!(out.contains("v2") && !out.contains("v1"), "{out}");
}
