//! Host-side lifecycle of the lab container.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use df_core::paths::LabPaths;

use crate::config::ContainerConfig;
use crate::recovery::{self, InitState, RecoveryError};

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Recovery(#[from] RecoveryError),
    #[error("cannot prepare {path}: {reason}")]
    Prepare { path: PathBuf, reason: String },
    #[error("cannot run the container setup helper {path}: {reason}")]
    Helper { path: PathBuf, reason: String },
    #[error("container setup failed: {0}")]
    Setup(String),
    #[error("the lab init did not become ready within {0:?}: {1}")]
    NotReady(Duration, String),
}

/// A running lab container. Dropping it does not stop it; call [`Container::stop`].
pub struct Container {
    pub lab: String,
    pub init_pid: i32,
    setup: Child,
    paths: LabPaths,
    stderr: std::sync::Arc<std::sync::Mutex<String>>,
    stopping: AtomicBool,
    cgroup: Option<PathBuf>,
}

/// How a stop went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopReport {
    pub graceful: bool,
    pub forced: bool,
}

impl Container {
    /// Starts the container. Dead runtime state from a killed run is reclaimed first; a live or
    /// unreadable one is refused. Lab files are never touched.
    ///
    /// The setup helper gets a parent-death signal for the **calling thread**: call this from a
    /// thread that lives as long as the lab.
    pub fn start(
        cfg: &ContainerConfig,
        setup_helper: &Path,
        paths: &LabPaths,
    ) -> Result<Container, StartError> {
        recovery::reclaim_container(paths, cfg.cgroup.as_deref())?;
        let prep = |p: &Path| {
            std::fs::create_dir_all(p).map_err(|e| StartError::Prepare {
                path: p.to_path_buf(),
                reason: e.to_string(),
            })
        };
        prep(&cfg.run_dir)?;
        prep(&cfg.socket_dir)?;
        prep(&cfg.lab_root)?;
        prep(&cfg.lab_root.join("run"))?;
        let cfg_path = cfg.run_dir.join("container.json");
        df_core::fsutil::write_json_atomic(&cfg_path, cfg, 0o600).map_err(|e| {
            StartError::Prepare {
                path: cfg_path.clone(),
                reason: e.to_string(),
            }
        })?;
        let mut setup = Command::new(setup_helper)
            .arg(&cfg_path)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| StartError::Helper {
                path: setup_helper.to_path_buf(),
                reason: e.to_string(),
            })?;
        // Never drop the helper's or the init's stderr (pitfall 4): keep it for the error report.
        let stderr = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        if let Some(mut e) = setup.stderr.take() {
            let sink = stderr.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = e.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut s = sink.lock().unwrap_or_else(|p| p.into_inner());
                    s.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if s.len() > 64 * 1024 {
                        let cut = s.len() - 32 * 1024;
                        s.drain(..cut);
                    }
                }
            });
        }
        let stdout = setup.stdout.take().expect("piped");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let mut r = BufReader::new(stdout);
            let _ = r.read_line(&mut line);
            let _ = tx.send(line);
            // Keep draining so the init never blocks on a full pipe.
            let mut sink = String::new();
            while r.read_line(&mut sink).map(|n| n > 0).unwrap_or(false) {
                sink.clear();
            }
        });
        let line = rx.recv_timeout(Duration::from_secs(10)).unwrap_or_default();
        let Some(init_pid) = line
            .trim()
            .strip_prefix("INIT_PID ")
            .and_then(|p| p.parse::<i32>().ok())
        else {
            let _ = setup.kill();
            let status = setup.wait().ok();
            std::thread::sleep(Duration::from_millis(50));
            let err = stderr.lock().unwrap_or_else(|p| p.into_inner()).clone();
            return Err(StartError::Setup(format!(
                "{} (helper {})",
                df_core::redact::redact(err.trim()),
                status.map_or("killed".into(), |s| s.to_string())
            )));
        };
        let state = InitState {
            lab: cfg.lab.clone(),
            init_pid,
            init_starttime: recovery::starttime(init_pid).unwrap_or(0),
            setup_pid: setup.id() as i32,
            host_pid: std::process::id() as i32,
            boot_id: recovery::boot_id(),
            started: chrono::Utc::now().to_rfc3339(),
            cgroup: cfg.cgroup.clone(),
        };
        df_core::fsutil::write_json_atomic(&paths.init_state(), &state, 0o600).map_err(|e| {
            StartError::Prepare {
                path: paths.init_state(),
                reason: e.to_string(),
            }
        })?;
        Ok(Container {
            lab: cfg.lab.clone(),
            init_pid,
            setup,
            paths: paths.clone(),
            stderr,
            stopping: AtomicBool::new(false),
            cgroup: cfg.cgroup.clone(),
        })
    }

    /// Waits until the init answers on `/lab/run/init.sock`.
    pub fn wait_ready(&mut self, timeout: Duration) -> Result<(), StartError> {
        let deadline = Instant::now() + timeout;
        let sock = self.paths.init_socket();
        while Instant::now() < deadline {
            if std::os::unix::net::UnixStream::connect(&sock).is_ok() {
                return Ok(());
            }
            if let Ok(Some(status)) = self.setup.try_wait() {
                return Err(StartError::Setup(format!(
                    "init exited during start ({status}): {}",
                    self.stderr_tail()
                )));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Err(StartError::NotReady(timeout, self.stderr_tail()))
    }

    /// The last lines the setup helper and the init wrote to stderr, redacted.
    pub fn stderr_tail(&self) -> String {
        let s = self
            .stderr
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let tail: Vec<&str> = s.lines().rev().take(20).collect();
        df_core::redact::redact(&tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.setup.try_wait(), Ok(None))
    }

    /// Waits for the container to exit by itself.
    pub fn wait(&mut self) -> Option<std::process::ExitStatus> {
        let s = self.setup.wait().ok();
        self.cleanup_runtime();
        s
    }

    /// Stops the container: SIGTERM to the init, then SIGKILL after `grace`. Killing pid 1 kills
    /// every process of the pid namespace. Safe to call repeatedly.
    ///
    /// This is the guarded entry point; the work is in [`Container::teardown`], a separate
    /// function, so the teardown never re-enters the guard (pitfall 3).
    pub fn stop(&mut self, grace: Duration) -> StopReport {
        if self.stopping.swap(true, Ordering::SeqCst) {
            // Already stopping: wait for the first stop to finish rather than failing.
            let _ = self.setup.wait();
            return StopReport {
                graceful: false,
                forced: false,
            };
        }
        self.teardown(grace)
    }

    fn teardown(&mut self, grace: Duration) -> StopReport {
        let mut report = StopReport {
            graceful: true,
            forced: false,
        };
        if matches!(self.setup.try_wait(), Ok(None)) {
            // SAFETY: signalling the init pid we started.
            unsafe { libc::kill(self.init_pid, libc::SIGTERM) };
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline && matches!(self.setup.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(20));
            }
            if matches!(self.setup.try_wait(), Ok(None)) {
                report.graceful = false;
                report.forced = true;
                // SAFETY: as above.
                unsafe { libc::kill(self.init_pid, libc::SIGKILL) };
                let _ = self.setup.wait();
            }
        }
        let _ = self.setup.wait();
        self.cleanup_runtime();
        report
    }

    fn cleanup_runtime(&self) {
        let _ = std::fs::remove_file(self.paths.init_state());
        let _ = std::fs::remove_file(self.paths.init_socket());
        let _ = std::fs::remove_dir(self.paths.run().join("rootfs"));
        if let Some(cg) = &self.cgroup {
            let _ = crate::cgroup::remove(cg);
        }
    }
}
