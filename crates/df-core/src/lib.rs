//! Core model of the Dark Factory.
//!
//! Everything here is plain data plus the rules around it: spec intake, role settings,
//! the lab layout, status, the hash-chained audit log, CI failure fingerprints and the
//! secret-redaction helper. No process or container management lives in this crate.

pub mod audit;
pub mod fsutil;
pub mod model;
pub mod paths;
pub mod redact;
pub mod roles;
pub mod settings;
pub mod spec;
pub mod status;
pub mod tasks;

pub use roles::{HarnessId, Role, RoleSetting, RolesConfig};
