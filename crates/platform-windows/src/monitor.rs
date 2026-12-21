//! Lifecycle management for Windows traffic monitoring threads.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, bounded};
use engine::counters::TrafficCounters;
use engine::flow::FlowTable;
use parking_lot::{Mutex, RwLock};
use tracing::info;

use crate::error::PlatformError;
use crate::{flow_listener, iphelper, packet_counter, process};

const REFRESH_MIN_INTERVAL: Duration = Duration::from_millis(500);
const REAPER_INTERVAL: Duration = Duration::from_secs(30);

/// Entry point for starting live Windows network traffic monitoring.
pub struct Monitor;

/// Active monitoring session exposing per-PID byte deltas.
pub struct MonitorHandle {
    counters: Arc<Mutex<TrafficCounters>>,
    stop: Arc<AtomicBool>,
}

impl Monitor {
    /// Seeds the flow table and starts flow, counter, refresher, and reaper
    /// background threads.
    pub fn start() -> Result<MonitorHandle, PlatformError> {
        let mut initial = FlowTable::new();
        initial.replace_from_snapshot(iphelper::snapshot_connections());
        let flow_table = Arc::new(RwLock::new(initial));
        let counters = Arc::new(Mutex::new(TrafficCounters::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (refresh_tx, refresh_rx) = bounded(1);

        let _flow_thread = flow_listener::spawn(Arc::clone(&flow_table))?;
        let _counter_thread = packet_counter::spawn(
            Arc::clone(&flow_table),
            Arc::clone(&counters),
            refresh_tx,
        )?;
        spawn_refresher(
            Arc::clone(&flow_table),
            refresh_rx,
            Arc::clone(&stop),
        )?;
        spawn_reaper(Arc::clone(&flow_table), Arc::clone(&stop))?;

        info!("Windows network monitor started");
        Ok(MonitorHandle { counters, stop })
    }
}

impl MonitorHandle {
    /// Drains and returns accumulated `(down_bytes, up_bytes)` per PID since
    /// the previous call.
    pub fn take_counters(&self) -> HashMap<u32, (u64, u64)> {
        self.counters.lock().take()
    }
}

impl Drop for MonitorHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn spawn_refresher(
    flow_table: Arc<RwLock<FlowTable>>,
    rx: Receiver<()>,
    stop: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>, PlatformError> {
    thread::Builder::new()
        .name("nm-flow-refresher".to_string())
        .spawn(move || {
            let mut last_refresh = Instant::now() - REFRESH_MIN_INTERVAL;
            while rx.recv().is_ok() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if last_refresh.elapsed() < REFRESH_MIN_INTERVAL {
                    continue;
                }
                let snap = iphelper::snapshot_connections();
                flow_table.write().merge_from_snapshot(snap);
                last_refresh = Instant::now();
            }
        })
        .map_err(|err| PlatformError::WinDivertOpen(err.to_string()))
}

fn spawn_reaper(
    flow_table: Arc<RwLock<FlowTable>>,
    stop: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>, PlatformError> {
    thread::Builder::new()
        .name("nm-flow-reaper".to_string())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(REAPER_INTERVAL);
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                flow_table.write().retain_pids(process::is_alive);
            }
        })
        .map_err(|err| PlatformError::WinDivertOpen(err.to_string()))
}
