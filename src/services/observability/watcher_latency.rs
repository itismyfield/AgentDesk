use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use serde::Serialize;

pub const ATTACH_TIMEOUT: Duration = Duration::from_secs(60);

const SWEEP_MIN_INTERVAL: Duration = Duration::from_secs(1);

const BUCKET_UPPER_BOUNDS_SEC: [f64; 9] = [0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 30.0, 45.0, 60.0];

#[derive(Debug, Clone, Copy)]
struct AttachRecord {
    attached_at: Instant,
}

#[derive(Debug, Default)]
struct HistogramState {
    bucket_counts: [u64; BUCKET_UPPER_BOUNDS_SEC.len()],
    sum_seconds: f64,
    count: u64,
    last_sweep_at: Option<Instant>,
}

impl HistogramState {
    fn observe(&mut self, latency: Duration) {
        let secs = latency.as_secs_f64();
        for (idx, upper) in BUCKET_UPPER_BOUNDS_SEC.iter().enumerate() {
            if secs <= *upper {
                self.bucket_counts[idx] = self.bucket_counts[idx].saturating_add(1);
                break;
            }
        }
        self.sum_seconds += secs;
        self.count = self.count.saturating_add(1);
    }
}

#[derive(Debug)]
pub struct WatcherLatencyMetrics {
    pending: DashMap<u64, AttachRecord>,
    attach_total: AtomicU64,
    timeout_total: AtomicU64,
    histogram: Mutex<HistogramState>,
}

impl Default for WatcherLatencyMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl WatcherLatencyMetrics {
    pub fn new() -> Self {
        Self {
            pending: DashMap::new(),
            attach_total: AtomicU64::new(0),
            timeout_total: AtomicU64::new(0),
            histogram: Mutex::new(HistogramState::default()),
        }
    }

    pub fn record_attach(&self, channel_id: u64) {
        self.record_attach_at(channel_id, Instant::now());
    }

    fn record_attach_at(&self, channel_id: u64, now: Instant) {
        self.attach_total.fetch_add(1, Ordering::Relaxed);
        self.pending
            .insert(channel_id, AttachRecord { attached_at: now });
        self.maybe_sweep(now);
    }

    pub fn record_first_relay(&self, channel_id: u64) {
        self.record_first_relay_at(channel_id, Instant::now());
    }

    fn record_first_relay_at(&self, channel_id: u64, now: Instant) {
        let Some((_, rec)) = self.pending.remove(&channel_id) else {
            return;
        };
        let elapsed = now.saturating_duration_since(rec.attached_at);
        if elapsed > ATTACH_TIMEOUT {
            self.timeout_total.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if let Ok(mut h) = self.histogram.lock() {
            h.observe(elapsed);
        }
    }

    fn maybe_sweep(&self, now: Instant) {
        let Ok(mut h) = self.histogram.lock() else {
            return;
        };
        if let Some(last) = h.last_sweep_at {
            if now.saturating_duration_since(last) < SWEEP_MIN_INTERVAL {
                return;
            }
        }
        let stale: Vec<u64> = self
            .pending
            .iter()
            .filter_map(|entry| {
                let key = *entry.key();
                let age = now.saturating_duration_since(entry.value().attached_at);
                if age > ATTACH_TIMEOUT {
                    Some(key)
                } else {
                    None
                }
            })
            .collect();
        let mut evicted: u64 = 0;
        for key in stale {
            if self.pending.remove(&key).is_some() {
                evicted = evicted.saturating_add(1);
            }
        }
        if evicted > 0 {
            self.timeout_total.fetch_add(evicted, Ordering::Relaxed);
        }
        h.last_sweep_at = Some(now);
    }

    pub fn snapshot(&self) -> WatcherLatencySnapshot {
        let now = Instant::now();
        self.maybe_sweep(now);
        let attach_total = self.attach_total.load(Ordering::Relaxed);
        let timeout_total = self.timeout_total.load(Ordering::Relaxed);
        let (buckets, sum_seconds, count) = if let Ok(h) = self.histogram.lock() {
            let mut cumulative = [0_u64; BUCKET_UPPER_BOUNDS_SEC.len()];
            let mut acc: u64 = 0;
            for (idx, c) in h.bucket_counts.iter().enumerate() {
                acc = acc.saturating_add(*c);
                cumulative[idx] = acc;
            }
            let mut buckets = Vec::with_capacity(BUCKET_UPPER_BOUNDS_SEC.len());
            for (idx, upper) in BUCKET_UPPER_BOUNDS_SEC.iter().enumerate() {
                buckets.push(WatcherLatencyBucket {
                    le_seconds: *upper,
                    cumulative_count: cumulative[idx],
                });
            }
            (buckets, h.sum_seconds, h.count)
        } else {
            (Vec::new(), 0.0, 0)
        };
        WatcherLatencySnapshot {
            attach_total,
            timeout_total,
            pending_attaches: self.pending.len() as u64,
            histogram: WatcherLatencyHistogram {
                buckets,
                sum_seconds,
                count,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WatcherLatencyBucket {
    pub le_seconds: f64,
    pub cumulative_count: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WatcherLatencyHistogram {
    pub buckets: Vec<WatcherLatencyBucket>,
    pub sum_seconds: f64,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WatcherLatencySnapshot {
    pub attach_total: u64,
    pub timeout_total: u64,
    pub pending_attaches: u64,
    pub histogram: WatcherLatencyHistogram,
}

static GLOBAL: OnceLock<Arc<WatcherLatencyMetrics>> = OnceLock::new();

pub fn global() -> Arc<WatcherLatencyMetrics> {
    GLOBAL
        .get_or_init(|| Arc::new(WatcherLatencyMetrics::new()))
        .clone()
}

pub fn record_attach(channel_id: u64) {
    global().record_attach(channel_id);
}

pub fn record_first_relay(channel_id: u64) {
    global().record_first_relay(channel_id);
}
