//! Project intake from chat: link parsing, the generated spec and the request channel.

use std::path::Path;
use std::process::Command;

use df_cli::host::project::{
    generate_registration_spec, handle_project_request, parse_repo_link, project_name_from_repo,
};
use df_core::model::Board;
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

fn lab(root: &Path) -> LabPaths {
    let dir = root.join("lab");
    std::fs::create_dir_all(&dir).unwrap();
    LabPaths {
        dir,
        name: "t".into(),
    }
}

#[test]
fn repo_link_parsing() {
    for l in [
        "git@github.com:owner/repo.git",
        "git@github.com:owner/repo",
        "ssh://git@github.com/owner/repo.git",
        "ssh://git@github.com/owner/repo",
        "https://github.com/owner/repo.git",
        "https://github.com/owner/repo",
        "https://github.com/owner/repo/",
        "http://github.com/owner/repo.git",
        "http://github.com/owner/repo",
    ] {
        assert_eq!(parse_repo_link(l).as_deref(), Ok("owner/repo"), "{l}");
    }
    for l in [
        "git@gitlab.com:owner/repo.git",
        "https://bitbucket.org/owner/repo",
        "https://evilgithub.com/owner/repo",
        "https://github.com/../repo",
        "https://github.com/owner/..",
        "https://github.com/-owner/repo",
        "https://github.com/owner/-repo",
        "https://github.com/owner",
        "https://github.com//repo",
        "https://github.com/owner/repo/extra",
        "https://github.com/ow ner/repo",
        "git@github.com:owner/re po",
        "",
        "owner/repo",
    ] {
        assert!(parse_repo_link(l).is_err(), "{l}");
    }
    assert_eq!(
        project_name_from_repo("Owner/My-Repo").as_deref(),
        Ok("my-repo")
    );
    assert!(project_name_from_repo("owner/re.po").is_err());
}

#[test]
fn generated_spec_lints() {
    let spec = generate_registration_spec("demo", "owner/demo");
    assert!(df_core::spec::lint(&spec).is_empty(), "{spec}");
}

#[test]
fn project_request_from_orchestrator() {
    let tmp = tempfile::tempdir().unwrap();
    let remote = fake_remote(tmp.path());
    let lab = lab(tmp.path());
    let p = handle_project_request(&lab, "https://github.com/owner/demo", Some(&remote)).unwrap();
    assert_eq!(p.name, "demo");
    let board = Board::load(&lab.board()).unwrap();
    assert!(board.get("demo").is_some());
    assert!(lab.specs().join(format!("{}.md", p.spec_sha256)).exists());
    assert!(lab.projects().join("demo/repo/.git").exists());
    // The lab reports it; it never reads as a message from the user.
    let mails = Mail::new(&lab.dir).read("orchestrator");
    assert!(mails.iter().any(|m| m.from == "lab"
        && m.kind == df_hub::mail::Kind::Report
        && m.body.contains("New project queued: **demo**")));
    assert!(mails.iter().all(|m| m.from != "user"));
}

#[test]
fn project_request_name_clash() {
    let tmp = tempfile::tempdir().unwrap();
    let remote = fake_remote(tmp.path());
    let lab = lab(tmp.path());
    let first =
        handle_project_request(&lab, "git@github.com:owner/demo.git", Some(&remote)).unwrap();
    let link = "https://github.com/other/demo";
    let err = handle_project_request(&lab, link, Some(&remote)).unwrap_err();
    assert!(err.contains("already on the board"), "{err}");
    let board = Board::load(&lab.board()).unwrap();
    assert_eq!(board.projects.len(), 1);
    assert_eq!(board.get("demo").unwrap().repo, first.repo);
    // The error is the reply; it is not mailed again later, to arrive after a retry.
    let mails = Mail::new(&lab.dir).read("orchestrator");
    assert!(mails.iter().all(|m| !m.body.contains(link)), "{mails:?}");
}

#[test]
fn project_request_failure_cleans_up() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = lab(tmp.path());
    let link = "https://github.com/owner/demo";
    let res = handle_project_request(&lab, link, Some("/nonexistent"));
    assert!(res.is_err());
    assert!(!lab.dir.join("intake/demo.md").exists());
    let board = Board::load(&lab.board()).unwrap();
    assert!(board.get("demo").is_none());
    assert!(Mail::new(&lab.dir).read("orchestrator").is_empty());
}

#[test]
fn project_request_non_orchestrator_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = df_init::InitPaths {
        lab: tmp.path().join("lab"),
        hub_socket: tmp.path().join("no-hub.sock"),
        harness_dir: tmp.path().join("harness"),
        login_dir: tmp.path().join("login"),
        profile_dir: tmp.path().join("profile"),
    };
    let sup = df_init::Supervisor::new(paths);
    let req = df_init::proto::InitRequest::ProjectRequest {
        link: "https://github.com/owner/demo".into(),
    };
    let reply = df_init::server::handle(&sup, "coordinator-ghost", req);
    assert!(!reply.ok);
    let err = reply.error.unwrap_or_default();
    assert!(err.contains("cannot request a project"), "{err}");
}

#[test]
fn project_request_no_clone_from_field() {
    let init = df_init::proto::InitRequest::ProjectRequest {
        link: "https://github.com/owner/demo".into(),
    };
    let v = serde_json::to_value(&init).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"op": "project_request", "link": "https://github.com/owner/demo"})
    );
    let back: df_init::proto::InitRequest = serde_json::from_value(v).unwrap();
    assert!(matches!(
        back,
        df_init::proto::InitRequest::ProjectRequest { ref link } if link == "https://github.com/owner/demo"
    ));

    let hub = df_hub::proto::HubRequest::ProjectRequest {
        link: "https://github.com/owner/demo".into(),
    };
    let v = serde_json::to_value(&hub).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"op": "project_request", "link": "https://github.com/owner/demo"})
    );
    // A smuggled clone_from is ignored, never honoured.
    let smuggled = serde_json::json!({"op": "project_request", "link": "l", "clone_from": "/etc"});
    let init_req: df_init::proto::InitRequest = serde_json::from_value(smuggled.clone())
        .expect("deserializing InitRequest::ProjectRequest with ignored field");
    let df_init::proto::InitRequest::ProjectRequest { link } = init_req else {
        panic!("expected InitRequest::ProjectRequest");
    };
    assert_eq!(link, "l");

    let hub_req: df_hub::proto::HubRequest = serde_json::from_value(smuggled)
        .expect("deserializing HubRequest::ProjectRequest with ignored field");
    let df_hub::proto::HubRequest::ProjectRequest { link } = hub_req else {
        panic!("expected HubRequest::ProjectRequest");
    };
    assert_eq!(link, "l");
}
