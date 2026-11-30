//! `df-init`: pid 1 of the lab container. It starts, owns, reaps and restarts every agent process;
//! delivers messages into live sessions; and serves the in-container team commands on
//! `/lab/run/init.sock`. Agents keep running when the Coordinator that started them restarts,
//! because their parent is the init, never the Coordinator.

pub mod proto;
pub mod server;
pub mod supervisor;
pub mod table;

use std::sync::Arc;
use std::time::Duration;

pub use supervisor::{InitPaths, Supervisor};

/// The init's main loop. Never returns while the lab runs; exits 0 after a graceful shutdown.
pub fn main() -> ! {
    let args: Vec<String> = std::env::args().collect();
    let lab = args
        .windows(2)
        .find(|w| w[0] == "--lab")
        .map(|w| w[1].clone())
        .unwrap_or_else(|| "main".into());
    eprintln!("df-init: lab {lab} starting (pid {})", std::process::id());
    if std::process::id() == 1 {
        std::thread::spawn(|| df_sandbox::exec::reap_orphans_forever());
    }
    // SIGTERM from the host: graceful shutdown.
    static TERM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn on_term(_: libc::c_int) {
        TERM.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let paths = InitPaths::default();
    let _ = std::fs::create_dir_all(paths.lab.join("run"));
    let _ = std::fs::create_dir_all(paths.lab.join("state"));
    // Egress: forward 127.0.0.1:3128 to the host proxy.
    std::thread::spawn(|| {
        if let Err(e) = df_sandbox::egress::forward(
            df_core::paths::inside::PROXY_ADDR,
            df_core::paths::inside::PROXY_SOCKET.into(),
        ) {
            eprintln!("df-init: egress forwarder failed: {e}");
        }
    });
    let sup = Supervisor::new(paths.clone());
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d2 = done.clone();
    let s2 = sup.clone();
    std::thread::spawn(move || {
        let flag = d2.clone();
        let shutdown: Arc<dyn Fn() + Send + Sync> =
            Arc::new(move || flag.store(true, std::sync::atomic::Ordering::SeqCst));
        if let Err(e) = server::serve(
            s2,
            std::path::Path::new(df_core::paths::inside::INIT_SOCKET),
            shutdown,
        ) {
            eprintln!(
                "df-init: cannot serve {}: {e}",
                df_core::paths::inside::INIT_SOCKET
            );
            std::process::exit(1);
        }
    });
    sup.boot();
    let mut n: u64 = 0;
    loop {
        if done.load(std::sync::atomic::Ordering::SeqCst) {
            eprintln!("df-init: stopped");
            std::process::exit(0);
        }
        if TERM.swap(false, std::sync::atomic::Ordering::SeqCst) {
            sup.shutdown();
            eprintln!("df-init: stopped on SIGTERM");
            std::process::exit(0);
        }
        sup.tick();
        if n.is_multiple_of(40) {
            sup.heartbeat();
            sup.resume_parked();
        }
        n += 1;
        std::thread::sleep(Duration::from_millis(250));
    }
}
