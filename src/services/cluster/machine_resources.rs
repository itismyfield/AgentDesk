use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Map, Value};

#[cfg(target_os = "macos")]
mod command;
mod gpu;
#[cfg(any(test, target_os = "macos"))]
mod memory;
mod network;
mod sampler;
pub mod store;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const MIN_SAMPLE_TTL: Duration = Duration::from_secs(30);
const MIN_AVAILABLE_MEMORY_PERCENT: f64 = 15.0;
const MIN_IDLE_CPU_PERCENT: f64 = 10.0;

#[derive(Default)]
struct Resources {
    sample: Option<MachineResources>,
    views: HashMap<String, Instant>,
}

static SNAPSHOT: LazyLock<RwLock<Resources>> = LazyLock::new(Default::default);

#[derive(Clone, Debug, Serialize)]
pub(crate) struct MachineResources {
    pub schema: u32,
    pub observed_at_ms: i64,
    pub expires_at_ms: i64,
    pub sample_interval_ms: u64,
    pub cpu: CpuResources,
    pub memory: Option<MemoryResources>,
    pub disks: Vec<DiskResources>,
    pub gpus: Vec<GpuResources>,
    pub network: Option<NetworkResources>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct CpuResources {
    pub model: String,
    pub physical_cores: Option<usize>,
    pub logical_cores: usize,
    pub usage_percent: Option<f32>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct MemoryResources {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DiskResources {
    pub name: String,
    pub mount_point: String,
    pub kind: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct GpuResources {
    pub name: String,
    pub usage_percent: Option<f32>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub shared_memory: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct NetworkResources {
    pub interface: String,
    pub wired: bool,
    pub received_bytes_per_sec: Option<u64>,
    pub transmitted_bytes_per_sec: Option<u64>,
}

pub(crate) fn publish(capabilities: &mut Map<String, Value>) {
    capabilities.insert(
        "machine_resources".into(),
        SNAPSHOT
            .read()
            .ok()
            .and_then(|s| s.sample.as_ref().and_then(|s| serde_json::to_value(s).ok()))
            .unwrap_or(Value::Null),
    );
}

pub(crate) fn strained(node: &Value) -> bool {
    let sample = &node["capabilities"]["machine_resources"];
    let now = chrono::Utc::now().timestamp_millis();
    if sample["expires_at_ms"].as_i64().is_none_or(|at| at <= now) {
        return false;
    }
    let memory = &sample["memory"];
    let available = memory["available_bytes"].as_f64();
    let total = memory["total_bytes"].as_f64().filter(|total| *total > 0.0);
    let low_memory = available
        .zip(total)
        .is_some_and(|(free, total)| free * 100.0 / total < MIN_AVAILABLE_MEMORY_PERCENT);
    let used = sample["cpu"]["usage_percent"].as_f64();
    low_memory || used.is_some_and(|used| 100.0 - used < MIN_IDLE_CPU_PERCENT)
}

pub const GPU_VIEW_HEADER: &str = "x-agentdesk-gpu-view";

pub fn view(instance: &str) {
    if let Ok(mut resources) = SNAPSHOT.write() {
        let now = Instant::now();
        resources.views.retain(|_, until| *until > now);
        resources
            .views
            .insert(instance.into(), now + Duration::from_secs(20));
    }
}

pub(crate) fn viewing(instance: &str) -> bool {
    SNAPSHOT.read().is_ok_and(|resources| {
        resources
            .views
            .get(instance)
            .is_some_and(|until| *until > Instant::now())
    })
}

pub(crate) fn spawn(instance_id: String, heartbeat_interval_secs: u64, api_base_url: Option<&str>) {
    let advertised_ip = api_base_url.and_then(network::advertised_ip);
    let ttl = MIN_SAMPLE_TTL.max(Duration::from_secs(
        heartbeat_interval_secs.saturating_mul(3),
    ));
    tokio::spawn(async move {
        let wired = network::wired_interfaces().await;
        let mut sampler = None;
        let mut gpu = gpu::GpuSampler::default();
        let mut interval = tokio::time::interval(SAMPLE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let wired = wired.clone();
            let result = tokio::task::spawn_blocking(move || {
                let mut sampler =
                    sampler.unwrap_or_else(|| sampler::Sampler::new(advertised_ip, wired));
                let snapshot = sampler.collect(ttl);
                (sampler, snapshot)
            })
            .await;
            let Ok((next_sampler, mut snapshot)) = result else {
                tracing::warn!("machine resource collector stopped unexpectedly");
                break;
            };
            sampler = Some(next_sampler);
            if viewing(&instance_id) {
                snapshot.gpus = gpu.collect().await;
            }
            if let Ok(mut cached) = SNAPSHOT.write() {
                cached.sample = Some(snapshot);
            }
        }
    });
}

fn valid_percent(value: f32) -> Option<f32> {
    (value.is_finite() && value >= 0.0).then(|| value.min(100.0))
}
