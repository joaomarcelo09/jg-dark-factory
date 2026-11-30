//! The lab container: one persistent, unprivileged container per lab.
//!
//! - [`config`]: what the container is made of (binds, binaries, login files, limits).
//! - [`setup`]: the namespace and mount setup, run in a fresh single-threaded helper process
//!   (`df-sandbox-setup`) that ends by exec'ing the lab's init as pid 1.
//! - [`cgroup`]: hard limits through a delegated cgroup v2 subtree.
//! - [`container`]: host-side start and stop.
//! - [`recovery`]: reclaiming runtime state whose owner is provably dead.
//! - [`exec`]: the streaming exec protocol served by the init over `/lab/run/init.sock`.
//! - [`lab`]: creating and destroying a lab's durable directories.

pub mod cgroup;
pub mod config;
pub mod container;
pub mod egress;
pub mod exec;
pub mod home;
pub mod lab;
pub mod recovery;
pub mod setup;

pub use config::{Bind, ContainerConfig};
pub use container::{Container, StartError};
