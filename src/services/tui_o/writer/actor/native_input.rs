//! The host supplies one source-bound input port to the existing writer poll.
use super::*;

#[derive(Clone)]
pub struct NativePort {
    #[cfg(unix)]
    pub inner: Arc<dyn EvidencePort>,
}

#[cfg(unix)]
pub struct Snapshot {
    pub generation: u64,
    pub registrations: Arc<[super::super::input_facts::native::Registration]>,
    pub registry_revisions: Vec<u64>,
    pub has_open_barrier: bool,
}

#[cfg(unix)]
pub type Terminal = Result<super::super::input_facts::native::terminal::RawWitness, String>;

#[cfg(unix)]
pub use super::super::input_notices::ownership::NoticeOwner;

#[cfg(unix)]
impl NativePort {
    pub(super) fn notice_lookup(
        &self,
    ) -> super::super::input_notices::ownership::Lookup<super::super::input_notices::NoticeOrigin>
    {
        let port = Arc::clone(&self.inner);
        Arc::new(move |origin, prompt, input_uuid, command_uuid| {
            port.notice_owner(origin, prompt, input_uuid, command_uuid)
        })
    }
}

#[cfg(unix)]
pub use crate::services::herdr_launch::clear_epoch::Epoch as SafetyEpoch;

#[cfg(unix)]
#[derive(Debug)]
pub struct SafetyObservation {
    pub origin: super::super::input_notices::NoticeOrigin,
    pub refusal_key: Option<String>,
}

#[cfg(unix)]
pub trait EvidencePort: Send + Sync {
    fn notice_owner(
        &self,
        _origin: &super::super::input_notices::NoticeOrigin,
        _prompt: &str,
        _input_uuid: &str,
        _command_uuid: Option<&str>,
    ) -> Result<NoticeOwner, String> {
        Ok(NoticeOwner::Other)
    }

    fn safety_epoch(&self) -> Option<SafetyEpoch> {
        None
    }

    fn safety_observations(
        &self,
        _epoch: SafetyEpoch,
        _observations: Vec<SafetyObservation>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }

    fn work_stamp(&self) -> std::task::Poll<Option<u64>> {
        std::task::Poll::Ready(None)
    }
    fn quiet_revisions(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Vec<u64>>> + Send + '_>> {
        Box::pin(async { None })
    }
    fn retry_pending(&self) -> bool {
        false
    }
    fn snapshot(
        &self,
        origin: super::super::input_notices::NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Snapshot, String>> + Send + '_>>;
    /// Only a quiescent source may reuse its snapshot; effect rechecks still use `snapshot`.
    fn snapshot_since<'a>(
        &'a self,
        origin: super::super::input_notices::NoticeOrigin,
        _known: Option<&'a [u64]>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Option<Snapshot>, String>> + Send + 'a>,
    > {
        Box::pin(async move { self.snapshot(origin).await.map(Some) })
    }
    fn offer(
        &self,
        observed: super::super::input_facts::native::Observation,
        current: super::super::input_facts::native::Observation,
        index: usize,
        origin: super::super::input_notices::NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + '_>>;
    fn abstain(
        &self,
        _observed: super::super::input_facts::native::Observation,
        _current: super::super::input_facts::native::Observation,
        _proofs: (
            Vec<super::super::input_facts::native::Barrier>,
            Vec<super::super::input_facts::native::Barrier>,
        ),
        _idle: bool,
        _origin: super::super::input_notices::NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async { Err("native abstention unavailable".into()) })
    }
    fn receipt(
        &self,
        _observed: super::super::input_facts::native::Observation,
        _current: super::super::input_facts::native::Observation,
        _origin: super::super::input_notices::NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + '_>>
    {
        Box::pin(async { Err("native receipt unavailable".into()) })
    }
    /// Proves the unterminated `tail` is the ended execution's whole strict closer for `ticket`.
    fn terminal(
        &self,
        _observed: super::super::input_facts::native::Observation,
        _ticket: super::super::input_facts::native::Registration,
        _tail: super::super::input_facts::native::terminal::Tail,
        _origin: super::super::input_notices::NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Terminal> + Send + '_>> {
        Box::pin(async { Err("native terminal proof unavailable".into()) })
    }
    fn retry(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>>;
}

pub fn spawn_native<P, L, A, B>(
    config: &WriterConfig,
    readers: Option<ReaderConfig>,
    writer: ChannelWriter<P, L, A>,
    provider: ShadowProvider,
    bindings: Arc<B>,
    (stop, resumed, unsettled, owing): (
        watch::Receiver<bool>,
        watch::Sender<bool>,
        Unsettled,
        Owing,
    ),
    native: Option<NativePort>,
) -> Option<JoinHandle<Option<StopCause>>>
where
    P: DiscordPort,
    L: DeliveryLease + 'static,
    A: AlarmSink + 'static,
    B: BindingEvents,
{
    let run = || {
        let commands = codex_submission::take_spawn_receiver();
        let transitions = transition_port::take_spawn_receiver();
        let projections = (unsettled, owing);
        tokio::spawn(run_publishing(
            writer,
            provider,
            bindings,
            (stop, resumed),
            projections,
            (None, readers, config.producer_absent, native),
            (commands, transitions),
        ))
    };
    config.enabled.then(run)
}

use super::super::host::HostIo;
/// A host's re-post turn for one channel writer.
pub type RepostTurn<I> = Box<
    dyn crate::services::tui_o::repost::runner::RepostHook<
            ChannelWriter<<I as HostIo>::Port, <I as HostIo>::Lease, <I as HostIo>::Alarms>,
        >,
>;

pub(in crate::services::tui_o::writer) fn hold(
    alarms: &impl AlarmSink,
    channel: u64,
    detail: &str,
) {
    use adk_failure_policy::{Failure, resolve};
    let _ = resolve(Failure::IntegrityUnproved, |policy_alarm| {
        hold_after_policy(alarms, channel, detail, policy_alarm);
    });
}

pub(in crate::services::tui_o::writer) fn hold_after_policy(
    alarms: &impl AlarmSink,
    channel: u64,
    detail: &str,
    policy_alarm: adk_failure_policy::Alarm,
) {
    tracing::error!(
        channel,
        detail,
        ?policy_alarm,
        "[tui_o] writer host held the channel"
    );
    let detail = format!("writer host: {detail}");
    alarms.raise(channel, WriterAlarm::Halted { detail });
}

pub(in crate::services::tui_o::writer) async fn stopped(mut stop: watch::Receiver<bool>) {
    if stop.wait_for(|stop| *stop).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// `step`'s output, or `None` once the writer was told to stop first.
pub(in crate::services::tui_o::writer) async fn unless_stopped<T>(
    stop: &watch::Receiver<bool>,
    step: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = stopped(stop.clone()) => None,
        output = step => Some(output),
    }
}
