//! No direct network; the egress proxy allows only the hosts of the harnesses the roles use and
//! the allowed registries.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, RwLock};

use df_core::roles::{HarnessId, Role, RoleSetting, RolesConfig};
use df_sandbox::egress::{self, EgressPolicy};

#[test]
fn egress_policy_holds_only_harnesses_in_use_and_registries() {
    let roles = RolesConfig::default(); // every role on claude-code
    let regs = vec!["index.crates.io:443".to_string()];
    let p = EgressPolicy::for_roles(&roles, &regs);
    assert!(p.allows("api.anthropic.com:443"));
    assert!(p.allows("index.crates.io:443"));
    assert!(
        !p.allows("chatgpt.com:443"),
        "codex host allowed while no role uses codex"
    );
    assert!(!p.allows("opencode.ai:443"));
    assert!(!p.allows("api.anthropic.com:80"));
    assert!(!p.allows("evil.example:443"));
    let mut roles = roles;
    roles.set(
        Role::Coder,
        RoleSetting::new(HarnessId::Codex, "gpt-5.5", None),
    );
    let p = EgressPolicy::for_roles(&roles, &regs);
    assert!(p.allows("chatgpt.com:443"));
    assert_eq!(p.allowed.len(), 3 + 3 + 1, "{:?}", p.allowed);
}

#[test]
fn the_generated_hosts_file_covers_the_allowed_hosts() {
    let roles = RolesConfig::default(); // every role on claude-code
    let regs = vec!["index.crates.io:443".to_string()];
    let p = EgressPolicy::for_roles(&roles, &regs);
    // A fake host resolver: one IP for api.anthropic.com, nothing for the rest.
    let file = egress::hosts_file(&p, "lab-live", |host| {
        if host == "api.anthropic.com" {
            vec!["203.0.113.7".parse::<std::net::IpAddr>().unwrap()]
        } else {
            Vec::new()
        }
    });
    assert!(file.contains("127.0.0.1 localhost"), "{file}");
    assert!(file.contains("127.0.0.1 lab-live"), "{file}");
    assert!(file.contains("203.0.113.7 api.anthropic.com"), "{file}");
    // Every allowed host is in the file; unresolved ones stay as comments (the proxy still
    // tunnels them by name), and nothing else resolves.
    for target in &p.allowed {
        let host = target.rsplit_once(':').unwrap().0;
        assert!(file.contains(host), "{host} missing from the hosts file");
    }
    assert!(
        file.contains("# index.crates.io did not resolve on the host"),
        "{file}"
    );
    assert!(!file.contains("evil.example"), "{file}");
    // No name server exists inside: a name outside /etc/hosts fails at once, never hangs.
    let resolv = egress::resolv_conf();
    assert!(resolv.contains("nameserver 127.0.0.1"), "{resolv}");
    assert!(resolv.contains("timeout:1"), "{resolv}");
}

fn proxy(
    policy: EgressPolicy,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    Arc<Mutex<Vec<egress::Decision>>>,
) {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("proxy.sock");
    let l = egress::bind(&sock).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        egress::serve(
            l,
            Arc::new(RwLock::new(policy)),
            Arc::new(move |d| s2.lock().unwrap().push(d)),
        )
    });
    (dir, sock, seen)
}

fn connect(sock: &std::path::Path, target: &str) -> (String, UnixStream, BufReader<UnixStream>) {
    let mut s = UnixStream::connect(sock).unwrap();
    write!(s, "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut status = String::new();
    r.read_line(&mut status).unwrap();
    let mut line = String::new();
    while r.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
        line.clear();
    }
    (status, s, r)
}

#[test]
fn egress_proxy_tunnels_allowed_and_refuses_the_rest() {
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = upstream.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for c in upstream.incoming() {
            let mut c = c.unwrap();
            let mut buf = [0u8; 5];
            c.read_exact(&mut buf).unwrap();
            c.write_all(b"pong!").unwrap();
        }
    });
    let mut policy = EgressPolicy::default();
    policy.allowed.insert(addr.clone());
    let (_d, sock, seen) = proxy(policy);
    let (status, mut s, mut r) = connect(&sock, &addr);
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    s.write_all(b"ping!").unwrap();
    let mut got = [0u8; 5];
    r.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"pong!");
    let (status, _, _) = connect(&sock, "evil.example:443");
    assert!(status.starts_with("HTTP/1.1 403"), "{status}");
    let mut plain = UnixStream::connect(&sock).unwrap();
    plain
        .write_all(b"GET http://evil.example/ HTTP/1.1\r\n\r\n")
        .unwrap();
    let mut out = String::new();
    BufReader::new(plain).read_line(&mut out).unwrap();
    assert!(out.starts_with("HTTP/1.1 405"), "{out}");
    std::thread::sleep(std::time::Duration::from_millis(100));
    let seen = seen.lock().unwrap();
    assert!(seen.iter().any(|d| d.allowed && d.target == addr));
    assert!(
        seen.iter()
            .any(|d| !d.allowed && d.target == "evil.example:443")
    );
}
