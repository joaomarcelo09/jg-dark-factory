//! `df-sandbox-setup <config.json>`: builds the lab container and execs its init as pid 1.

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: df-sandbox-setup <config.json>");
        std::process::exit(2);
    };
    let cfg: df_sandbox::ContainerConfig = match std::fs::read(&path)
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("df-sandbox-setup: cannot read {path}: {e}");
            std::process::exit(2);
        }
    };
    std::process::exit(df_sandbox::setup::run(&cfg));
}
