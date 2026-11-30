//! A minimal container init for the sandbox tests: reaps children and serves streaming exec on
//! `/lab/run/init.sock`. The product's init is `df-init`.

fn main() {
    // Reap every child, as pid 1 must.
    std::thread::spawn(|| df_sandbox::exec::reap_orphans_forever());
    let _ = std::fs::create_dir_all("/lab/run");
    if let Err(e) = df_sandbox::exec::serve_socket(std::path::Path::new("/lab/run/init.sock")) {
        eprintln!("testinit: {e}");
        std::process::exit(1);
    }
}
