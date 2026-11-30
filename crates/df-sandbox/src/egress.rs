//! No direct network: the container has only loopback. Agents reach the outside through an HTTP
//! CONNECT proxy on the host that allows only the hosts of the harnesses the lab's roles use and
//! the package registries the user allows. Inside the container, the init forwards
//! `127.0.0.1:3128` to the proxy's Unix socket (`/run/df/proxy.sock`).

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

use df_core::roles::RolesConfig;

/// The set of `host:port` the proxy lets through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EgressPolicy {
    pub allowed: BTreeSet<String>,
}

impl EgressPolicy {
    /// Hosts of the harnesses the roles use, plus the allowed registries. Nothing else.
    pub fn for_roles(roles: &RolesConfig, registries: &[String]) -> Self {
        let mut allowed = BTreeSet::new();
        for h in roles.harnesses_in_use() {
            allowed.extend(df_harness::adapter(h).egress_hosts());
        }
        allowed.extend(registries.iter().map(|r| normalize(r)));
        EgressPolicy { allowed }
    }

    pub fn allows(&self, target: &str) -> bool {
        self.allowed.contains(&normalize(target))
    }
}

fn normalize(target: &str) -> String {
    let t = target.trim().to_ascii_lowercase();
    if t.rsplit_once(':')
        .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
    {
        t
    } else {
        format!("{t}:443")
    }
}

/// One decision, for the audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub target: String,
    pub allowed: bool,
}

fn splice(
    a: impl Read + Write + Send + 'static + TryCloneStream,
    b: impl Read + Write + Send + 'static + TryCloneStream,
) {
    let (mut a_r, mut b_r) = (a.try_clone_stream(), b.try_clone_stream());
    let (mut a_w, mut b_w) = (a, b);
    let t = thread::spawn(move || {
        let _ = io::copy(&mut a_r, &mut b_w);
        b_w.shutdown_write();
    });
    let _ = io::copy(&mut b_r, &mut a_w);
    a_w.shutdown_write();
    let _ = t.join();
}

/// Both stream kinds the proxy splices.
pub trait TryCloneStream: Sized {
    fn try_clone_stream(&self) -> Self;
    fn shutdown_write(&self);
}

impl TryCloneStream for TcpStream {
    fn try_clone_stream(&self) -> Self {
        self.try_clone().expect("clone tcp stream")
    }
    fn shutdown_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

impl TryCloneStream for UnixStream {
    fn try_clone_stream(&self) -> Self {
        self.try_clone().expect("clone unix stream")
    }
    fn shutdown_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

/// Handles one proxy client: only `CONNECT host:port` to an allowed target is served.
/// Every decision is reported to `report` as soon as it is made, before any tunnel runs.
pub fn handle(
    client: UnixStream,
    policy: &RwLock<EgressPolicy>,
    report: &dyn Fn(Decision),
) -> io::Result<()> {
    let mut reader = BufReader::new(client.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut parts = request.split_whitespace();
    let (method, target) = (
        parts.next().unwrap_or(""),
        parts.next().unwrap_or("").to_string(),
    );
    let mut w = client.try_clone()?;
    if !method.eq_ignore_ascii_case("CONNECT") {
        report(Decision {
            target,
            allowed: false,
        });
        return w.write_all(
            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    }
    let allowed = policy
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .allows(&target);
    report(Decision {
        target: target.clone(),
        allowed,
    });
    if !allowed {
        let body = format!("dark-factory egress: {target} is not on the lab's allowlist\n");
        return w.write_all(
            format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
    }
    let upstream = match TcpStream::connect(normalize(&target)) {
        Ok(u) => u,
        Err(e) => {
            return w.write_all(format!("HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nX-Reason: {e}\r\nConnection: close\r\n\r\n").as_bytes());
        }
    };
    w.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
    // Any bytes the client sent after the header are already in `reader`'s buffer.
    let buffered = reader.buffer().to_vec();
    if !buffered.is_empty() {
        (&upstream).write_all(&buffered)?;
    }
    splice(client, upstream);
    Ok(())
}

/// Serves the proxy on a Unix socket until the listener fails. `on_decision` sees every request.
pub fn serve(
    listener: UnixListener,
    policy: Arc<RwLock<EgressPolicy>>,
    on_decision: Arc<dyn Fn(Decision) + Send + Sync>,
) {
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let (policy, cb) = (policy.clone(), on_decision.clone());
        thread::spawn(move || {
            let _ = conn.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = handle(conn, &policy, &*cb);
        });
    }
}

/// Inside the container: forwards TCP `listen` (127.0.0.1:3128) to the proxy's Unix socket.
pub fn forward(listen: &str, proxy_socket: PathBuf) -> io::Result<()> {
    let l = TcpListener::bind(listen)?;
    for conn in l.incoming() {
        let Ok(tcp) = conn else { continue };
        let sock = proxy_socket.clone();
        thread::spawn(move || {
            if let Ok(unix) = UnixStream::connect(&sock) {
                splice(tcp, unix);
            }
        });
    }
    Ok(())
}

/// Binds the proxy socket, replacing a dead one.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if path.exists() && UnixStream::connect(path).is_err() {
        std::fs::remove_file(path)?;
    }
    UnixListener::bind(path)
}
