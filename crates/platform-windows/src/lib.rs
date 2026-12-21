//! Windows-specific packet capture, flow tracking, shaping, and process info.

mod divert_handle;
mod elevation;
mod error;
mod flow_listener;
mod iphelper;
mod monitor;
mod packet_counter;
pub mod pipe_security;
mod process;
mod shaper;

pub use elevation::is_elevated;
pub use error::PlatformError;
pub use iphelper::snapshot_connections;
pub use monitor::{Monitor, MonitorHandle};
pub use process::{WindowsProcessResolver, is_alive};
