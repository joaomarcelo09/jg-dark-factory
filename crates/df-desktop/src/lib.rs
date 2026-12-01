//! The Dark Factory desktop: lab view, board, chat with the Orchestrator, memory and Settings.
//! Native iced, no web view. It talks to the host service's files and sockets only.

pub mod app;
pub mod board_view;
pub mod chat;
pub mod data;
pub mod failure;
pub mod observations;
pub mod theme;

/// A harness's model list, through the shared cache (one TTL with every other reader).
pub fn models(
    h: df_core::roles::HarnessId,
    cache: &std::path::Path,
    refresh: bool,
) -> Result<Vec<df_harness::Model>, String> {
    df_harness::model_cache::models(h, cache, refresh)
}
