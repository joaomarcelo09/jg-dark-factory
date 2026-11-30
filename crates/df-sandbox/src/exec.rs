//! Streaming exec: run a process inside the container, write to its stdin, read its output as it
//! comes, signal it, and learn how it exited.
//!
//! The protocol is newline-delimited JSON over the init's Unix socket (`/lab/run/init.sock`).
//! The client opens a connection and sends one [`Request::Exec`]; the connection then carries
//! [`ClientMsg`] from the client and [`ServerMsg`] from the server until the process exits.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecSpec {
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Exec(ExecSpec),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientMsg {
    Stdin(String),
    CloseStdin,
    Signal(i32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerMsg {
    Started {
        pid: i32,
    },
    Stdout(String),
    Stderr(String),
    Exit {
        code: Option<i32>,
        signal: Option<i32>,
    },
    Error(String),
}

fn send(w: &Mutex<UnixStream>, msg: &ServerMsg) -> io::Result<()> {
    let mut line = serde_json::to_string(msg).map_err(io::Error::other)?;
    line.push('\n');
    w.lock()
        .unwrap_or_else(|e| e.into_inner())
        .write_all(line.as_bytes())
}

/// Server side: runs `spec` and streams it over `conn` until it exits.
/// `reader` is the connection's buffered reader, positioned after the request line.
pub fn serve(
    conn: UnixStream,
    mut reader: BufReader<UnixStream>,
    spec: ExecSpec,
) -> io::Result<()> {
    let writer = Arc::new(Mutex::new(conn));
    let Some((prog, args)) = spec.argv.split_first() else {
        return send(&writer, &ServerMsg::Error("empty argv".into()));
    };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .env_clear()
        .envs(&spec.env)
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match spawn_tracked(&mut cmd) {
        Ok(c) => c,
        Err(e) => {
            return send(
                &writer,
                &ServerMsg::Error(format!("cannot start {prog}: {e}")),
            );
        }
    };
    let pid = child.id() as i32;
    send(&writer, &ServerMsg::Started { pid })?;
    let mut stdin = child.stdin.take();
    let pump = |mut r: Box<dyn Read + Send>, stderr: bool, w: Arc<Mutex<UnixStream>>| {
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match r.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let s = String::from_utf8_lossy(&buf[..n]).into_owned();
                        let msg = if stderr {
                            ServerMsg::Stderr(s)
                        } else {
                            ServerMsg::Stdout(s)
                        };
                        if send(&w, &msg).is_err() {
                            break;
                        }
                    }
                }
            }
        })
    };
    let out = pump(
        Box::new(child.stdout.take().expect("piped")),
        false,
        writer.clone(),
    );
    let err = pump(
        Box::new(child.stderr.take().expect("piped")),
        true,
        writer.clone(),
    );
    // Client messages: stdin, close, signal. A closed connection closes stdin.
    let ctl = thread::spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    drop(stdin.take());
                    break;
                }
                Ok(_) => match serde_json::from_str::<ClientMsg>(line.trim()) {
                    Ok(ClientMsg::Stdin(s)) => {
                        if let Some(i) = stdin.as_mut() {
                            let _ = i.write_all(s.as_bytes()).and_then(|_| i.flush());
                        }
                    }
                    Ok(ClientMsg::CloseStdin) => drop(stdin.take()),
                    Ok(ClientMsg::Signal(sig)) => {
                        // SAFETY: signalling our own child's process group.
                        unsafe { libc::kill(-pid, sig) };
                    }
                    Err(_) => {}
                },
            }
        }
    });
    let status = child.wait();
    untrack(pid);
    let status = status?;
    let _ = out.join();
    let _ = err.join();
    use std::os::unix::process::ExitStatusExt;
    send(
        &writer,
        &ServerMsg::Exit {
            code: status.code(),
            signal: status.signal(),
        },
    )?;
    let _ = writer
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .shutdown(std::net::Shutdown::Both);
    let _ = ctl.join();
    Ok(())
}

static TRACKED: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Spawns a child whose owner reaps it with `wait`; the orphan reaper leaves it alone. The
/// registry lock is held across the spawn so a child that exits at once is never stolen.
pub fn spawn_tracked(cmd: &mut Command) -> io::Result<std::process::Child> {
    let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
    let child = cmd.spawn()?;
    tracked.push(child.id() as i32);
    Ok(child)
}

/// `Command::output` for a child of the init: tracked, so the orphan reaper cannot reap it
/// before its own wait (which then fails with ECHILD, "No child processes").
pub fn output_tracked(cmd: &mut Command) -> io::Result<std::process::Output> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = spawn_tracked(cmd)?;
    let pid = child.id() as i32;
    let out = child.wait_with_output();
    untrack(pid);
    out
}

pub fn untrack(pid: i32) {
    TRACKED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|p| *p != pid);
}

/// As pid 1, reaps every child that nobody else waits for (orphans reparented to the init),
/// without stealing the exit status of tracked children.
pub fn reap_orphans_forever() -> ! {
    loop {
        // SAFETY: waitid with a zeroed siginfo out pointer; WNOWAIT only peeks.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let r = unsafe {
            libc::waitid(
                libc::P_ALL,
                0,
                &mut info,
                libc::WEXITED | libc::WNOWAIT | libc::__WALL,
            )
        };
        if r != 0 {
            thread::sleep(std::time::Duration::from_millis(200));
            continue;
        }
        // SAFETY: si_pid is valid for a waitid result.
        let pid = unsafe { info.si_pid() };
        if pid > 0
            && !TRACKED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&pid)
        {
            // SAFETY: reap that one pid.
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG | libc::__WALL) };
        } else {
            thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// Client side: a process running in the container.
pub struct ExecProcess {
    pub pid: i32,
    conn: UnixStream,
    pub events: mpsc::Receiver<ServerMsg>,
}

impl ExecProcess {
    pub fn spawn(socket: &Path, spec: &ExecSpec) -> io::Result<ExecProcess> {
        let mut conn = UnixStream::connect(socket)?;
        let mut req =
            serde_json::to_string(&Request::Exec(spec.clone())).map_err(io::Error::other)?;
        req.push('\n');
        conn.write_all(req.as_bytes())?;
        let mut reader = BufReader::new(conn.try_clone()?);
        let mut first = String::new();
        reader.read_line(&mut first)?;
        let pid = match serde_json::from_str::<ServerMsg>(first.trim()) {
            Ok(ServerMsg::Started { pid }) => pid,
            Ok(ServerMsg::Error(e)) => return Err(io::Error::other(e)),
            other => {
                return Err(io::Error::other(format!(
                    "unexpected exec reply: {other:?}"
                )));
            }
        };
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Ok(m) = serde_json::from_str::<ServerMsg>(line.trim()) {
                            let done = matches!(m, ServerMsg::Exit { .. });
                            if tx.send(m).is_err() || done {
                                break;
                            }
                        }
                    }
                }
            }
        });
        Ok(ExecProcess {
            pid,
            conn,
            events: rx,
        })
    }

    fn msg(&mut self, m: &ClientMsg) -> io::Result<()> {
        let mut s = serde_json::to_string(m).map_err(io::Error::other)?;
        s.push('\n');
        self.conn.write_all(s.as_bytes())
    }
    pub fn write_stdin(&mut self, data: &str) -> io::Result<()> {
        self.msg(&ClientMsg::Stdin(data.to_string()))
    }
    pub fn close_stdin(&mut self) -> io::Result<()> {
        self.msg(&ClientMsg::CloseStdin)
    }
    pub fn signal(&mut self, sig: i32) -> io::Result<()> {
        self.msg(&ClientMsg::Signal(sig))
    }

    /// Collects output until exit or `timeout`. Returns (stdout, stderr, exit).
    pub fn wait_output(&self, timeout: std::time::Duration) -> (String, String, Option<ServerMsg>) {
        let deadline = std::time::Instant::now() + timeout;
        let (mut out, mut err) = (String::new(), String::new());
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.events.recv_timeout(left) {
                Ok(ServerMsg::Stdout(s)) => out.push_str(&s),
                Ok(ServerMsg::Stderr(s)) => err.push_str(&s),
                Ok(m @ ServerMsg::Exit { .. }) => return (out, err, Some(m)),
                Ok(_) => {}
                Err(_) => return (out, err, None),
            }
        }
    }
}

/// A minimal init loop serving only exec requests (used by the sandbox tests; `df-init` serves
/// the same protocol plus the team commands).
pub fn serve_socket(path: &Path) -> io::Result<()> {
    let _ = std::fs::remove_file(path);
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        thread::spawn(move || {
            let Ok(clone) = conn.try_clone() else { return };
            let mut reader = BufReader::new(clone);
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                return;
            }
            match serde_json::from_str::<Request>(line.trim()) {
                Ok(Request::Exec(spec)) => {
                    let _ = serve(conn, reader, spec);
                }
                Err(e) => {
                    let w = Mutex::new(conn);
                    let _ = send(&w, &ServerMsg::Error(format!("bad request: {e}")));
                }
            }
        });
    }
    Ok(())
}
