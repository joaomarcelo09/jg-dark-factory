//! The Dark Factory desktop: lab view, board, chat with the Orchestrator, memory and Settings.
//! Native iced, no web view. It talks to the host service's files and sockets only.

pub mod app;
pub mod chat;
pub mod data;

/// A harness's model list, from the shared cache (refreshed on demand).
pub fn models(
    h: df_core::roles::HarnessId,
    cache: &std::path::Path,
) -> Result<Vec<df_harness::Model>, String> {
    let file = cache.join(format!("{}.json", h.as_str()));
    if let Some(m) = std::fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
    {
        return Ok(m);
    }
    let a = df_harness::adapter(h);
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let bin = df_harness::resolve::resolve_binary(
        a.as_ref(),
        &home,
        &std::env::var("PATH").unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    let list = a.list_models(&bin, &home, &df_harness::RealRunner)?;
    let _ = df_core::fsutil::write_json_atomic(&file, &list, 0o644);
    Ok(list)
}
