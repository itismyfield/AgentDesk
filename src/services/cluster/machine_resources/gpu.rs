use super::GpuResources;
#[cfg(target_os = "macos")]
use super::command::run as command;

#[cfg(target_os = "macos")]
mod macos;

#[derive(Default)]
pub(super) struct GpuSampler {
    #[cfg(target_os = "macos")]
    previous: Vec<GpuResources>,
}

impl GpuSampler {
    #[cfg(target_os = "macos")]
    pub(super) async fn collect(&mut self) -> Vec<GpuResources> {
        if let Some(devices) = macos::collect().await {
            self.previous = devices;
        } else {
            // Retain static device names across driver errors, never old load.
            for gpu in &mut self.previous {
                gpu.usage_percent = None;
                gpu.memory_used_bytes = None;
            }
        }
        self.previous.clone()
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) async fn collect(&mut self) -> Vec<GpuResources> {
        Vec::new()
    }
}
