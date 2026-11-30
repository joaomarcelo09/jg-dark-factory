//! Real-container test helpers: every lifecycle test runs a real container (no fakes).
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use df_core::paths::{LabPaths, StatePaths};
use df_sandbox::config::Bind;
use df_sandbox::exec::{ExecProcess, ExecSpec, ServerMsg};
use df_sandbox::{Container, ContainerConfig};

pub struct TestLab {
    pub state: tempfile::TempDir,
    pub paths: LabPaths,
}

impl TestLab {
    pub fn new(name: &str) -> TestLab {
        let state = tempfile::tempdir().unwrap();
        let paths = StatePaths::new(state.path()).lab(name);
        df_sandbox::lab::create(&paths).unwrap();
        TestLab { state, paths }
    }

    pub fn config(&self, extra: Vec<Bind>) -> ContainerConfig {
        let init = PathBuf::from(env!("CARGO_BIN_EXE_df-sandbox-testinit"));
        let mut binds = ContainerConfig::system_binds();
        binds.push(Bind::ro(&init, "/opt/df/bin/df-init"));
        binds.extend(extra);
        ContainerConfig {
            lab: self.paths.name.clone(),
            lab_root: self.paths.root(),
            run_dir: self.paths.run(),
            socket_dir: self.paths.run().join("sock"),
            binds,
            init_argv: vec![
                "/opt/df/bin/df-init".into(),
                "--lab".into(),
                self.paths.name.clone(),
            ],
            init_env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            hostname: format!("lab-{}", self.paths.name),
            cgroup: None,
        }
    }

    pub fn start(&self, extra: Vec<Bind>) -> Container {
        let mut c = Container::start(
            &self.config(extra),
            Path::new(env!("CARGO_BIN_EXE_df-sandbox-setup")),
            &self.paths,
        )
        .unwrap_or_else(|e| panic!("container start failed: {e}"));
        c.wait_ready(Duration::from_secs(10))
            .unwrap_or_else(|e| panic!("container not ready: {e}"));
        c
    }

    pub fn sock(&self) -> PathBuf {
        self.paths.init_socket()
    }

    /// Runs a shell command in the container and returns (stdout, stderr, exit code).
    pub fn sh(&self, script: &str) -> (String, String, Option<i32>) {
        self.sh_in(script, "/lab")
    }

    pub fn sh_in(&self, script: &str, cwd: &str) -> (String, String, Option<i32>) {
        let spec = ExecSpec {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: [("PATH".to_string(), "/usr/bin:/bin".to_string())].into(),
            cwd: cwd.into(),
        };
        let p = ExecProcess::spawn(&self.sock(), &spec).expect("exec");
        let (out, err, exit) = p.wait_output(Duration::from_secs(20));
        let code = match exit {
            Some(ServerMsg::Exit { code, .. }) => code,
            _ => None,
        };
        (out, err, code)
    }
}
