use super::*;
use crate::services::discord::router::{IntakeRequest, TurnKind, boot_probe};
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Paused<I: HostIo> {
    io: Arc<I>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Semaphore>,
    once: AtomicBool,
}
impl<I: HostIo> HostIo for Paused<I> {
    type Port = I::Port;
    type Lease = I::Lease;
    type Alarms = I::Alarms;
    type Bindings = I::Bindings;
    fn port(&self) -> impl Future<Output = Arc<Self::Port>> + Send {
        self.io.port()
    }
    async fn port_for(&self, channel: u64) -> Result<Arc<Self::Port>, String> {
        if !self.once.swap(true, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.clone().acquire_owned().await.unwrap().forget();
        }
        self.io.port_for(channel).await
    }
    fn execution_permit(&self, channel: u64) -> Option<Result<Arc<OwnerPermit>, String>> {
        self.io.execution_permit(channel)
    }
    fn input_ready(&self, channel: u64, provider: ShadowProvider) {
        self.io.input_ready(channel, provider);
    }
    fn producer_observation(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl Future<Output = Option<crate::services::tui_o::writer::ProducerObservation>> + Send
    {
        self.io.producer_observation(channel, provider)
    }
    fn lease(&self) -> Self::Lease {
        self.io.lease()
    }
    fn writer_unavailable(&self, channel: u64) {
        self.io.writer_unavailable(channel);
    }
    fn alarms(&self) -> Self::Alarms {
        self.io.alarms()
    }
    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<Self::Bindings> {
        self.io.bindings(channel, provider)
    }
    fn late_adopt_enabled(&self) -> bool {
        self.io.late_adopt_enabled()
    }
    fn activation_facts(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl Future<Output = Result<ActivationFacts, String>> + Send {
        self.io.activation_facts(channel, provider)
    }
    fn intake_fence(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl Future<Output = Result<host::FencedFacts, String>> + Send {
        self.io.intake_fence(channel, provider)
    }
    fn local_custody(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Result<host::Custody, String> {
        self.io.local_custody(channel, provider)
    }
    fn intake_busy(&self, channel: u64) -> impl Future<Output = bool> + Send {
        self.io.intake_busy(channel)
    }
    fn adopted(&self, channel: u64, provider: ShadowProvider) {
        self.io.adopted(channel, provider);
    }
}

#[path = "boot_input_more_tests.rs"]
mod more_tests;
