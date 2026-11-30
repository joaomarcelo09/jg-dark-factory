//! Host services (`df-hub`): everything that guards the lab boundary. The container reaches them
//! through the hub's Unix socket (`/run/df/hub.sock`).

pub mod broker;
pub mod ci;
pub mod control;
pub mod mail;
pub mod proto;
pub mod summary;
pub mod usage;
pub mod watchdog;
