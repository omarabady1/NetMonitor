//! On-demand WinDivert packet interception and pacing shaper controller.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use crossbeam_channel::Sender;
use engine::flow::FlowTable;
use engine::policy::{PacketAction, PolicySnapshot};
use engine::process::ProcessResolver;
use engine::shaper::{DelayHeap, ShaperDecision, ShaperEngine};
use parking_lot::{Condvar, Mutex, RwLock};
use protocol::Direction;
use tracing::{debug, info, warn};
use windivert_sys::address::WINDIVERT_ADDRESS;
use windivert_sys::{WinDivertFlags, WinDivertLayer, WinDivertParam};

use crate::divert_handle::{DivertHandle, is_no_data};
use crate::error::PlatformError;
use crate::packet_counter::parse_flow_key;
use crate::process::WindowsProcessResolver;

const FILTER: &str = "!loopback and (ip or ipv6)";
const SHAPER_PRIORITY: i16 = 1000;
const MAX_PACKET_BYTES: usize = 65_575;
const SHAPER_QUEUE_LENGTH: u64 = 8192;
const SHAPER_QUEUE_SIZE: u64 = 8 * 1024 * 1024;

struct QueuedPacket {
    data: Vec<u8>,
    addr: WINDIVERT_ADDRESS,
}

struct DelayQueueInner {
    heap: DelayHeap<QueuedPacket>,
    flush_and_stop: bool,
}

struct SharedDelayQueue {
    epoch: Instant,
    inner: Mutex<DelayQueueInner>,
    cv: Condvar,
}

impl SharedDelayQueue {
    fn new() -> Self {
        Self {
            epoch: Instant::now(),
            inner: Mutex::new(DelayQueueInner {
                heap: DelayHeap::new(),
                flush_and_stop: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos().min(u64::MAX as u128) as u64
    }
}

struct ActiveShaper {
    handle: Arc<DivertHandle>,
    queue: Arc<SharedDelayQueue>,
    capture_thread: Option<thread::JoinHandle<()>>,
    sched_thread: Option<thread::JoinHandle<()>>,
}

pub(crate) struct ShaperController {
    policy: Arc<ArcSwap<PolicySnapshot>>,
    flow_table: Arc<RwLock<FlowTable>>,
    resolver: Arc<WindowsProcessResolver>,
    refresh_tx: Sender<()>,
    active: Mutex<Option<ActiveShaper>>,
}

impl ShaperController {
    pub(crate) fn new(
        flow_table: Arc<RwLock<FlowTable>>,
        resolver: Arc<WindowsProcessResolver>,
        refresh_tx: Sender<()>,
    ) -> Self {
        Self {
            policy: Arc::new(ArcSwap::from_pointee(PolicySnapshot::default())),
            flow_table,
            resolver,
            refresh_tx,
            active: Mutex::new(None),
        }
    }

    pub(crate) fn apply_policy(
        &self,
        policy: PolicySnapshot,
    ) -> Result<(), PlatformError> {
        let needed = policy.is_shaping_needed();
        self.policy.store(Arc::new(policy));

        let mut active = self.active.lock();
        match (needed, active.as_ref()) {
            (true, None) => {
                *active = Some(self.start_shaper()?);
            }
            (true, Some(running)) => {
                running.queue.cv.notify_one();
            }
            (false, Some(_)) => {
                if let Some(running) = active.take() {
                    stop_shaper(running);
                }
            }
            (false, None) => {}
        }
        Ok(())
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.lock().is_some()
    }

    fn start_shaper(&self) -> Result<ActiveShaper, PlatformError> {
        let handle = Arc::new(DivertHandle::open(
            FILTER,
            WinDivertLayer::Network,
            SHAPER_PRIORITY,
            WinDivertFlags::new(),
        )?);
        let _ =
            handle.set_param(WinDivertParam::QueueLength, SHAPER_QUEUE_LENGTH);
        let _ = handle.set_param(WinDivertParam::QueueSize, SHAPER_QUEUE_SIZE);

        let queue = Arc::new(SharedDelayQueue::new());
        let cap_handle = Arc::clone(&handle);
        let cap_queue = Arc::clone(&queue);
        let cap_policy = Arc::clone(&self.policy);
        let cap_flows = Arc::clone(&self.flow_table);
        let cap_resolver = Arc::clone(&self.resolver);
        let cap_refresh = self.refresh_tx.clone();

        let capture_thread = thread::Builder::new()
            .name("nm-shaper-capture".to_string())
            .spawn(move || {
                capture_loop(
                    cap_handle,
                    cap_queue,
                    cap_policy,
                    cap_flows,
                    cap_resolver,
                    cap_refresh,
                );
            })
            .map_err(|err| PlatformError::WinDivertOpen(err.to_string()))?;

        let sched_handle = Arc::clone(&handle);
        let sched_queue = Arc::clone(&queue);
        let sched_thread = thread::Builder::new()
            .name("nm-shaper-sched".to_string())
            .spawn(move || scheduler_loop(sched_handle, sched_queue))
            .map_err(|err| PlatformError::WinDivertOpen(err.to_string()))?;

        info!("Traffic shaper started (handle opened at priority +1000)");
        Ok(ActiveShaper {
            handle,
            queue,
            capture_thread: Some(capture_thread),
            sched_thread: Some(sched_thread),
        })
    }
}

fn stop_shaper(mut running: ActiveShaper) {
    running.handle.shutdown_recv();
    if let Some(join) = running.capture_thread.take() {
        let _ = join.join();
    }
    {
        let mut inner = running.queue.inner.lock();
        inner.flush_and_stop = true;
        running.queue.cv.notify_all();
    }
    if let Some(join) = running.sched_thread.take() {
        let _ = join.join();
    }
    drop(running);
    info!("Traffic shaper stopped and handle closed");
}

fn capture_loop(
    handle: Arc<DivertHandle>,
    queue: Arc<SharedDelayQueue>,
    policy_swap: Arc<ArcSwap<PolicySnapshot>>,
    flow_table: Arc<RwLock<FlowTable>>,
    resolver: Arc<WindowsProcessResolver>,
    refresh_tx: Sender<()>,
) {
    let mut engine = ShaperEngine::new();
    let mut buf = vec![0u8; MAX_PACKET_BYTES];

    loop {
        let (len, addr) = match handle.recv(&mut buf) {
            Ok(pkt) => pkt,
            Err(err) if is_no_data(&err) => break,
            Err(err) => {
                warn!(error = %err, "WinDivert shaper recv error");
                continue;
            }
        };

        let outbound = addr.outbound();
        let direction = if outbound {
            Direction::Upload
        } else {
            Direction::Download
        };
        let pid = match parse_flow_key(&buf[..len], outbound) {
            Some(key) => lookup_pid(&flow_table, &key, &refresh_tx),
            None => 0,
        };
        let app_key = resolver.resolve(pid).app_key;
        let policy = policy_swap.load();

        if matches!(
            policy.evaluate(&app_key, direction),
            PacketAction::PassThrough
        ) {
            reinject(&handle, &buf[..len], &addr);
            continue;
        }

        let now_ns = queue.now_ns();
        let mut inner = queue.inner.lock();
        let queued = inner.heap.queued_bytes(&app_key, direction);
        match engine
            .decide(&policy, &app_key, direction, len as u64, queued, now_ns)
        {
            ShaperDecision::SendNow => {
                drop(inner);
                reinject(&handle, &buf[..len], &addr);
            }
            ShaperDecision::Drop => {}
            ShaperDecision::Delay { release_ns } => {
                let pkt = QueuedPacket {
                    data: buf[..len].to_vec(),
                    addr,
                };
                let earliest = inner
                    .heap
                    .push(release_ns, app_key, direction, len as u64, pkt);
                drop(inner);
                if earliest {
                    queue.cv.notify_one();
                }
            }
        }
    }
}

fn scheduler_loop(handle: Arc<DivertHandle>, queue: Arc<SharedDelayQueue>) {
    loop {
        let mut inner = queue.inner.lock();
        if inner.flush_and_stop {
            let remaining = inner.heap.drain_all();
            drop(inner);
            for pkt in remaining {
                reinject(&handle, &pkt.data, &pkt.addr);
            }
            break;
        }

        let now_ns = queue.now_ns();
        let due = inner.heap.pop_due(now_ns);
        if !due.is_empty() {
            drop(inner);
            for pkt in due {
                reinject(&handle, &pkt.data, &pkt.addr);
            }
            continue;
        }

        match inner.heap.next_release_ns() {
            Some(next_ns) => {
                let wait = Duration::from_nanos(next_ns.saturating_sub(now_ns));
                queue.cv.wait_for(&mut inner, wait);
            }
            None => {
                queue.cv.wait(&mut inner);
            }
        }
    }
}

fn lookup_pid(
    flow_table: &Arc<RwLock<FlowTable>>,
    key: &engine::flow::FlowKey,
    refresh_tx: &Sender<()>,
) -> u32 {
    if let Some(pid) = flow_table.read().lookup(key) {
        return pid;
    }
    let _ = refresh_tx.try_send(());
    0
}

fn reinject(handle: &DivertHandle, data: &[u8], addr: &WINDIVERT_ADDRESS) {
    if let Err(err) = handle.send(data, addr) {
        debug!(error = %err, "WinDivert shaper send failed");
    }
}
