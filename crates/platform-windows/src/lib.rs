//! Windows-specific packet capture, flow tracking, and process resolution.

mod elevation;
mod error;
mod flow_listener;
mod iphelper;
mod monitor;
mod packet_counter;
mod process;

pub use elevation::is_elevated;
pub use error::PlatformError;
pub use iphelper::snapshot_connections;
pub use monitor::{Monitor, MonitorHandle};
pub use process::{WindowsProcessResolver, is_alive};
