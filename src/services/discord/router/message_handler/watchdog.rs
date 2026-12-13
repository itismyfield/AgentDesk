use super::*;
#[cfg(unix)]
use crate::services::discord::tmux::{HostSnapshot, WatchHost};

#[cfg(unix)]
#[derive(Clone)]
struct PausedTurnWatcherAttachRequest {
    shared: Arc<SharedData>,
    http: Arc<serenity::Http>,
    provider: ProviderKind,
    channel_id: serenity::ChannelId,
    tmux_session_name: String,
    output_path: String,
    initial_offset: u64,
    source: &'static str,
    thread_parent_channel_id: Option<serenity::ChannelId>,
}

#[cfg(unix)]
impl PausedTurnWatcherAttachRequest {
    async fn attach_for_inflight(
        self,
        row: &mut InflightTurnState,
        effects: impl WatcherEffects,
    ) -> Option<serenity::ChannelId> {
        let host = HostSnapshot::read(
            &self.shared,
            &self.provider,
            self.channel_id,
            &self.tmux_session_name,
        )
        .await;
        let owner = attach_paused_turn_watcher_inner(self, true, host, effects).ok()?;
        record_watcher_owner(row, owner);
        Some(owner)
    }
}

#[cfg(unix)]
trait WatcherEffects: Send + 'static {
    fn has_live_pane(&self, session: &str) -> bool;
    fn spawn(&self, start: impl FnOnce());
}

#[cfg(unix)]
struct RuntimeWatcherEffects;

#[cfg(unix)]
impl WatcherEffects for RuntimeWatcherEffects {
    fn has_live_pane(&self, session: &str) -> bool {
        crate::services::tmux_diagnostics::tmux_session_has_live_pane(session)
    }

    fn spawn(&self, start: impl FnOnce()) {
        start();
    }
}

#[cfg(unix)]
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct PendingPausedWatcherAttachKey {
    channel_id: u64,
    tmux_session_name: String,
}

#[cfg(unix)]
impl PendingPausedWatcherAttachKey {
    fn new(channel_id: serenity::ChannelId, tmux_session_name: &str) -> Self {
        Self {
            channel_id: channel_id.get(),
            tmux_session_name: tmux_session_name.to_string(),
        }
    }
}

#[cfg(unix)]
static PENDING_PAUSED_WATCHER_ATTACHES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashSet<PendingPausedWatcherAttachKey>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

#[cfg(unix)]
const PAUSED_WATCHER_COLD_START_RETRY_ATTEMPTS: u32 = 180;
#[cfg(unix)]
const PAUSED_WATCHER_COLD_START_RETRY_DELAY: std::time::Duration =
    std::time::Duration::from_secs(1);

#[cfg(unix)]
fn active_watcher_owner_for_tmux(
    shared: &Arc<SharedData>,
    tmux_session_name: &str,
) -> Option<serenity::ChannelId> {
    let owner_channel_id = shared
        .tmux_watchers
        .owner_channel_for_tmux_session(tmux_session_name)?;
    let handle = shared.tmux_watchers.get(&owner_channel_id)?;
    // A restored owner may now run another session's watcher; that one is not this session's.
    (handle.tmux_session_name == tmux_session_name
        && !handle.cancel.load(std::sync::atomic::Ordering::Relaxed))
    .then_some(owner_channel_id)
}

#[cfg(all(test, unix))]
fn pending_for_test(channel: serenity::ChannelId, session: &str) -> bool {
    PENDING_PAUSED_WATCHER_ATTACHES
        .lock()
        .expect("pending paused watcher attach lock poisoned")
        .contains(&PendingPausedWatcherAttachKey::new(channel, session))
}

#[cfg(unix)]
fn remove_pending_paused_watcher_attach(key: &PendingPausedWatcherAttachKey) {
    let mut guard = PENDING_PAUSED_WATCHER_ATTACHES
        .lock()
        .expect("pending paused watcher attach lock poisoned");
    guard.remove(key);
}

#[cfg(unix)]
fn schedule_pending_paused_turn_watcher_attach(
    request: PausedTurnWatcherAttachRequest,
    host: Arc<HostSnapshot>,
    effects: impl WatcherEffects,
) {
    let key = PendingPausedWatcherAttachKey::new(request.channel_id, &request.tmux_session_name);
    {
        let mut guard = PENDING_PAUSED_WATCHER_ATTACHES
            .lock()
            .expect("pending paused watcher attach lock poisoned");
        if !guard.insert(key.clone()) {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::debug!(
                "  [{ts}] ↻ Pending paused tmux watcher attach already scheduled for channel {} — tmux {}",
                request.channel_id,
                request.tmux_session_name
            );
            return;
        }
    }

    if tokio::runtime::Handle::try_current().is_err() {
        remove_pending_paused_watcher_attach(&key);
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!(
            "  [{ts}] ↻ Unable to schedule paused tmux watcher retry for channel {} — no Tokio runtime",
            request.channel_id
        );
        return;
    }

    super::super::super::task_supervisor::spawn_observed(
        "pending_paused_turn_watcher_attach",
        async move {
            for attempt in 1..=PAUSED_WATCHER_COLD_START_RETRY_ATTEMPTS {
                tokio::time::sleep(PAUSED_WATCHER_COLD_START_RETRY_DELAY).await;
                if let Some(owner) =
                    active_watcher_owner_for_tmux(&request.shared, &request.tmux_session_name)
                {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        "  [{ts}] ↻ Skipping stale paused tmux watcher cold-start retry for channel {} via attempt {attempt}; tmux {} is already owned by {}",
                        request.channel_id,
                        request.tmux_session_name,
                        owner
                    );
                    remove_pending_paused_watcher_attach(&key);
                    return;
                }

                // Each attempt re-reads the host: a Herdr launch since scheduling skips the tmux wait.
                let herdr = host.refresh_sync(&request.tmux_session_name) == WatchHost::Herdr;
                if herdr || effects.has_live_pane(&request.tmux_session_name) {
                    let owner =
                        attach_paused_turn_watcher_inner(request.clone(), false, host, effects);
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        "  [{ts}] ↻ Re-attached paused tmux watcher for channel {} via cold-start retry attempt {attempt}; owner={:?}",
                        request.channel_id,
                        owner
                    );
                    remove_pending_paused_watcher_attach(&key);
                    return;
                }
            }

            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ↻ Giving up paused tmux watcher retry for channel {} after {} attempts — tmux {} never became live",
                request.channel_id,
                PAUSED_WATCHER_COLD_START_RETRY_ATTEMPTS,
                request.tmux_session_name
            );
            remove_pending_paused_watcher_attach(&key);
        },
    );
}

#[cfg(all(test, unix))]
fn test_attach_request(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    tmux_session_name: &str,
    output_path: &str,
    initial_offset: u64,
    source: &'static str,
) -> PausedTurnWatcherAttachRequest {
    PausedTurnWatcherAttachRequest {
        shared: shared.clone(),
        http: Arc::new(serenity::Http::new("Bot test-token")),
        provider: provider.clone(),
        channel_id,
        tmux_session_name: tmux_session_name.to_string(),
        output_path: output_path.to_string(),
        initial_offset,
        source,
        thread_parent_channel_id: None,
    }
}

/// Attaches the paused turn watcher and records its owner on the inflight row; `None` when the
/// pane is a Herdr execution no reconcile admitted, which leaves registry and row untouched.
#[allow(clippy::too_many_arguments)]
pub(super) async fn attach_paused_turn_watcher_for_inflight(
    shared: &Arc<SharedData>,
    http: Arc<serenity::Http>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    tmux_session_name: Option<String>,
    output_path: Option<String>,
    initial_offset: u64,
    source: &'static str,
    thread_parent_channel_id: Option<serenity::ChannelId>,
    inflight_state: &mut InflightTurnState,
) -> Option<serenity::ChannelId> {
    #[cfg(unix)]
    if let (Some(tmux_session_name), Some(output_path)) = (tmux_session_name, output_path) {
        let request = PausedTurnWatcherAttachRequest {
            shared: shared.clone(),
            http,
            provider: provider.clone(),
            channel_id,
            tmux_session_name,
            output_path,
            initial_offset,
            source,
            thread_parent_channel_id,
        };
        return request
            .attach_for_inflight(inflight_state, RuntimeWatcherEffects)
            .await;
    }
    #[cfg(not(unix))]
    {
        let _ = (
            shared,
            http,
            provider,
            tmux_session_name,
            output_path,
            initial_offset,
        );
        let _ = (source, thread_parent_channel_id);
    }
    record_watcher_owner(inflight_state, channel_id);
    Some(channel_id)
}

/// When `tui_o` owns the body, takes over and pauses the run's live watcher and returns its owner.
/// `None` leaves the legacy paused attach to the caller.
pub(super) fn attach_intake_turn_watcher(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    tmux_session_name: Option<&str>,
    has_output_path: bool,
    inflight_state: &mut InflightTurnState,
) -> Option<serenity::ChannelId> {
    #[cfg(unix)]
    if let (Some(tmux_session_name), true) = (tmux_session_name, has_output_path)
        && crate::services::tui_o::cutover::peek_o_owns_tui_output_for_channel(
            inflight_state.channel_id,
            inflight_state.runtime_kind,
        ) == Ok(true)
    {
        let owner = active_watcher_owner_for_tmux(shared, tmux_session_name)
            .inspect(|owner| open_turn_pause_window(shared, *owner))
            .unwrap_or(channel_id);
        record_watcher_owner(inflight_state, owner);
        return Some(owner);
    }
    #[cfg(not(unix))]
    let _ = (
        shared,
        channel_id,
        tmux_session_name,
        has_output_path,
        inflight_state,
    );
    None
}

fn record_watcher_owner(inflight_state: &mut InflightTurnState, owner: serenity::ChannelId) {
    if inflight_state.set_watcher_owner_channel_id(owner.get()) {
        let outcome = crate::services::discord::inflight::save_inflight_state_if_identity_unchanged(
            inflight_state,
            "attach_paused_turn_watcher_for_inflight",
        );
        if !matches!(
            outcome,
            crate::services::discord::inflight::GuardedSaveOutcome::Saved
        ) {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!("  [{ts}]   ⚠ inflight owner-channel save skipped: {outcome:?}");
        }
    }
}

#[cfg(unix)]
fn attach_paused_turn_watcher_inner(
    request: PausedTurnWatcherAttachRequest,
    allow_cold_start_retry: bool,
    host: Arc<HostSnapshot>,
    effects: impl WatcherEffects,
) -> Result<serenity::ChannelId, super::super::super::tmux::WatchWithheld> {
    let channel_id = request.channel_id;
    let mut watcher_owner_channel_id = channel_id;

    {
        // A Herdr pane has no tmux to wait for; it goes straight to the admission check.
        let host_now = host.refresh_sync(&request.tmux_session_name);
        let existing_owner_for_tmux =
            active_watcher_owner_for_tmux(&request.shared, &request.tmux_session_name).is_some();
        let tmux_live =
            host_now == WatchHost::Herdr || effects.has_live_pane(&request.tmux_session_name);
        if !tmux_live && !existing_owner_for_tmux {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ↻ Deferring paused tmux watcher attach for channel {} ({}) — tmux {} is not live yet",
                channel_id,
                request.source,
                request.tmux_session_name
            );
            if allow_cold_start_retry {
                schedule_pending_paused_turn_watcher_attach(request, host, effects);
            }
            return Ok(watcher_owner_channel_id);
        }

        let PausedTurnWatcherAttachRequest {
            ref shared,
            http,
            provider,
            tmux_session_name,
            output_path,
            initial_offset,
            source,
            thread_parent_channel_id,
            ..
        } = request;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let paused = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let resume_offset = Arc::new(std::sync::Mutex::new(None::<u64>));
        let pause_epoch = Arc::new(std::sync::atomic::AtomicU64::new(u64::from(
            !allow_cold_start_retry,
        )));
        let turn_delivered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let last_heartbeat_ts_ms = Arc::new(std::sync::atomic::AtomicI64::new(
            super::super::super::tmux_watcher_now_ms(),
        ));
        let handle = TmuxWatcherHandle {
            tmux_session_name: tmux_session_name.clone(),
            output_path: output_path.clone(),
            paused: paused.clone(),
            resume_offset: resume_offset.clone(),
            cancel: cancel.clone(),
            pause_epoch: pause_epoch.clone(),
            turn_delivered: turn_delivered.clone(),
            last_heartbeat_ts_ms: last_heartbeat_ts_ms.clone(),
        };
        let claim = super::super::super::tmux::claim_or_reuse_watcher_for_host(
            &shared.tmux_watchers,
            channel_id,
            handle,
            &provider,
            source,
            super::super::super::tmux::thread_follow_up_parent_from_live(thread_parent_channel_id),
            host_now,
        )?;
        watcher_owner_channel_id = claim.owner_channel_id();
        if claim.should_spawn() {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ↻ Attaching tmux watcher for turn on channel {} ({})",
                channel_id,
                claim.as_str()
            );
            if claim.replaced_existing() {
                shared.record_tmux_watcher_reconnect(channel_id);
            }
            effects.spawn(|| {
                if tokio::runtime::Handle::try_current().is_ok() {
                    super::super::super::task_supervisor::spawn_observed_tmux_watcher(
                        "router_tmux_output_watcher",
                        shared.clone(),
                        tmux_session_name.clone(),
                        cancel.clone(),
                        super::super::super::tmux::tmux_output_watcher(
                            channel_id,
                            http,
                            shared.clone(),
                            output_path,
                            tmux_session_name,
                            initial_offset,
                            cancel,
                            paused,
                            resume_offset,
                            pause_epoch,
                            turn_delivered,
                            last_heartbeat_ts_ms,
                        ),
                    );
                } else {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] ↻ Unable to spawn tmux watcher for channel {} — no Tokio runtime",
                        channel_id
                    );
                }
            });
        }
    }

    // Deferred retries prepare their pause before claim and never pause a later owner.
    // Immediate turn starts still open a pause window before provider input.
    if !allow_cold_start_retry {
        return Ok(watcher_owner_channel_id);
    }

    open_turn_pause_window(&request.shared, watcher_owner_channel_id);
    Ok(watcher_owner_channel_id)
}

/// Pauses `owner`'s watcher under a new epoch before the turn's provider input.
#[cfg(unix)]
fn open_turn_pause_window(shared: &SharedData, owner: serenity::ChannelId) {
    if let Some(watcher) = shared.tmux_watchers.get(&owner) {
        watcher
            .pause_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        watcher
            .paused
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(all(test, unix))]
mod relay_state_contract_refs {
    //! #4268 — relay-state contract symbol anchor for the `pause_epoch` producer
    //! (compiler-checked existence). `open_turn_pause_window` is the sole
    //! production writer of `TmuxWatcherHandle::pause_epoch` (invariant I5),
    //! and it is a private fn nameable only from within `watchdog`, so its anchor
    //! lives here rather than in the central blocks.
    //!
    //! Gated `all(test, unix)` (not plain `test`): `open_turn_pause_window`
    //! is itself `#[cfg(unix)]`, so on windows test builds it is compiled out and
    //! a plain `#[cfg(test)]` anchor referencing it fails to compile (E0432,
    //! #4268 r3 / #4394). Matching its platform gate makes the anchor and the
    //! symbol appear/disappear together. `unix` is true on the required ubuntu
    //! `lint` clippy compile, so that required job still compiles this block and
    //! proves the symbol exists. `#[cfg(all(test, unix))]` is one of the two
    //! byte-exact cfg spellings the checker whitelists (the other is
    //! `#[cfg(test)]`); a windows-only gate is rejected because no required job
    //! compiles it.
    //!
    //! See the header on `inflight::store::relay_state_contract_refs` for the
    //! contract, the CI wiring, and why there are no `// sym:` labels.
    #[test]
    fn contract_symbols_exist() {
        let _ = super::open_turn_pause_window;
    }
}

#[cfg(all(test, unix))]
pub(in crate::services::discord) async fn incident_attach(
    shared: &Arc<SharedData>,
    http: Arc<serenity::Http>,
    row: &mut InflightTurnState,
    retry_after_precheck: bool,
) {
    let channel = serenity::ChannelId::new(row.channel_id);
    if retry_after_precheck {
        let request = PausedTurnWatcherAttachRequest {
            shared: shared.clone(),
            http,
            provider: ProviderKind::Claude,
            channel_id: channel,
            tmux_session_name: row.tmux_session_name.clone().unwrap(),
            output_path: row.output_path.clone().unwrap(),
            initial_offset: 0,
            source: "turn_start_headless",
            thread_parent_channel_id: None,
        };
        assert_eq!(
            attach_paused_turn_watcher_inner(
                request,
                false,
                Arc::new(HostSnapshot::new(WatchHost::Legacy)),
                RuntimeWatcherEffects,
            ),
            Ok(channel)
        );
    } else {
        assert_eq!(
            attach_paused_turn_watcher_for_inflight(
                shared,
                http,
                &ProviderKind::Claude,
                channel,
                row.tmux_session_name.clone(),
                row.output_path.clone(),
                0,
                "turn_start_headless",
                None,
                row,
            )
            .await,
            Some(channel)
        );
        assert!(!shared.tmux_watchers.contains_key(&channel));
        assert!(pending_for_test(
            channel,
            row.tmux_session_name.as_deref().unwrap()
        ));
    }
}

#[cfg(all(test, unix))]
mod cold_start_retry_tests {
    //! #5776: the after-precheck fixtures model completed runtime handoff state
    //! before invoking the real deferred attach; they do not replay scheduler timing.
    //! A retry must preserve that incarnation. A fresh retry still starts paused
    //! at epoch 1. Preparing that state before claim also avoids a late registry
    //! write to a replacement installed after the retry's own claim.
    use super::*;
    use crate::services::discord::{tmux, tmux_watcher_now_ms};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
    use tokio::time::{Duration, Instant, sleep_until};

    pub(super) struct WatcherProbe {
        session: String,
        live: AtomicBool,
        pub(super) checks: AtomicUsize,
        pub(super) spawns: AtomicUsize,
    }

    impl WatcherProbe {
        pub(super) fn new(session: &str, live: bool) -> Arc<Self> {
            Arc::new(Self {
                session: session.to_owned(),
                live: AtomicBool::new(live),
                checks: AtomicUsize::new(0),
                spawns: AtomicUsize::new(0),
            })
        }

        fn attach(
            self: &Arc<Self>,
            request: PausedTurnWatcherAttachRequest,
            initial: bool,
        ) -> serenity::ChannelId {
            attach_paused_turn_watcher_inner(
                request,
                initial,
                Arc::new(HostSnapshot::new(WatchHost::Legacy)),
                self.clone(),
            )
            .expect("a legacy attach is never withheld")
        }
    }

    impl WatcherEffects for Arc<WatcherProbe> {
        fn has_live_pane(&self, session: &str) -> bool {
            assert_eq!(session, self.session.as_str());
            self.checks.fetch_add(1, Relaxed);
            self.live.load(Relaxed)
        }

        fn spawn(&self, _start: impl FnOnce()) {
            self.spawns.fetch_add(1, Relaxed);
        }
    }

    pub(super) fn test_watcher_handle(
        tmux_session_name: &str,
        output_path: &str,
        paused: bool,
    ) -> TmuxWatcherHandle {
        TmuxWatcherHandle {
            tmux_session_name: tmux_session_name.to_string(),
            output_path: output_path.to_string(),
            paused: Arc::new(std::sync::atomic::AtomicBool::new(paused)),
            resume_offset: Arc::new(std::sync::Mutex::new(None)),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            pause_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            turn_delivered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            last_heartbeat_ts_ms: Arc::new(
                std::sync::atomic::AtomicI64::new(tmux_watcher_now_ms()),
            ),
        }
    }

    async fn retry_at(due: Instant) {
        sleep_until(due).await;
        tokio::task::yield_now().await;
    }

    #[tokio::test(start_paused = true)]
    async fn paused_watcher_uses_production_retry_budget() {
        let shared = super::super::super::super::make_shared_data_for_tests();
        let channel = serenity::ChannelId::new(9_106_180);
        let name = "AgentDesk-cold-retry-budget";
        let request = test_attach_request(
            &shared,
            &ProviderKind::Claude,
            channel,
            name,
            "/tmp/paused-retry-budget.jsonl",
            0,
            "turn_start_headless",
        );
        let probe = WatcherProbe::new(name, false);
        let duplicate = WatcherProbe::new(name, false);
        let start = Instant::now();
        assert_eq!(probe.attach(request.clone(), true), channel);
        assert_eq!(duplicate.attach(request, true), channel);
        let tick = Duration::from_millis(1);
        for attempt in 1..=180 {
            let due = start + Duration::from_secs(attempt);
            sleep_until(due - tick).await;
            assert_eq!(probe.checks.load(Relaxed), attempt as usize);
            assert!(pending_for_test(channel, name));
            retry_at(due).await;
            assert_eq!(probe.checks.load(Relaxed), attempt as usize + 1);
            assert_eq!(pending_for_test(channel, name), attempt < 180);
        }
        assert_eq!(duplicate.checks.load(Relaxed), 1);
        assert_eq!(duplicate.spawns.load(Relaxed), 0);
        assert_eq!(probe.spawns.load(Relaxed), 0);
        assert!(!shared.tmux_watchers.contains_key(&channel));
    }

    #[tokio::test(start_paused = true)]
    async fn deferred_paused_watcher_attach_retries_when_tmux_goes_live() {
        let shared = super::super::super::super::make_shared_data_for_tests();
        let channel = serenity::ChannelId::new(1485506232256168199);
        let tmux_name = format!(
            "AgentDesk-codex-cold-start-retry-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );

        let probe = WatcherProbe::new(&tmux_name, false);
        let request = test_attach_request(
            &shared,
            &ProviderKind::Codex,
            channel,
            &tmux_name,
            "/tmp/agentdesk-cold-start-retry-output.jsonl",
            42,
            "unit-test-cold-start-restore",
        );
        let owner = probe.attach(request, true);

        assert_eq!(owner, channel);
        assert!(
            !shared.tmux_watchers.contains_key(&channel),
            "cold-start attach must not create a dead-pane watcher immediately"
        );
        assert!(pending_for_test(channel, &tmux_name));

        probe.live.store(true, Relaxed);
        retry_at(Instant::now() + Duration::from_secs(1)).await;
        assert!(!pending_for_test(channel, &tmux_name));
        assert_eq!(probe.spawns.load(Relaxed), 1);
        let watcher = shared
            .tmux_watchers
            .get(&channel)
            .expect("retry should install a watcher slot");
        assert_eq!(watcher.tmux_session_name, tmux_name);
        assert_eq!(
            watcher.output_path,
            "/tmp/agentdesk-cold-start-retry-output.jsonl"
        );
        assert!(
            watcher.paused.load(std::sync::atomic::Ordering::Relaxed),
            "reattached restored-turn watcher must stay paused until turn bridge hands off"
        );
        assert_eq!(
            watcher
                .pause_epoch
                .load(std::sync::atomic::Ordering::Relaxed),
            1,
            "a fresh deferred attach must establish the first turn's pause epoch"
        );
    }

    fn assert_retry_after_precheck_preserves_handoff(source: &'static str) {
        let shared = super::super::super::super::make_shared_data_for_tests();
        let channel = serenity::ChannelId::new(1485506232256168202);
        let tmux_name = format!("AgentDesk-cold-start-after-precheck-{source}");
        let runtime_path = "/tmp/agentdesk-after-precheck-runtime.jsonl";
        let probe = WatcherProbe::new(&tmux_name, true);

        // R1: the scheduled retry has passed its owner precheck.
        assert_eq!(active_watcher_owner_for_tmux(&shared, &tmux_name), None);

        // H2: runtime handoff installs a healthy watcher and finishes unpausing
        // it before R resumes. Use the real registry claim to establish W.
        let active = test_watcher_handle(&tmux_name, runtime_path, false);
        active
            .pause_epoch
            .store(1, std::sync::atomic::Ordering::Relaxed);
        let cancel = active.cancel.clone();
        let paused = active.paused.clone();
        let pause_epoch = active.pause_epoch.clone();
        let epoch_before = pause_epoch.load(std::sync::atomic::Ordering::Relaxed);
        let claim = tmux::claim_or_reuse_watcher(
            &shared.tmux_watchers,
            channel,
            active,
            &ProviderKind::Codex,
            "turn_bridge_tmux_ready",
        );
        assert!(
            claim.should_spawn(),
            "handoff must install the first watcher"
        );
        assert_eq!(claim.owner_channel_id(), channel);
        assert!(!paused.load(std::sync::atomic::Ordering::Relaxed));

        // R2: execute the production deferred-retry caller after H2. Its
        // provisional wrapper path must not replace the runtime transcript.
        let request = test_attach_request(
            &shared,
            &ProviderKind::Codex,
            channel,
            &tmux_name,
            "/tmp/agentdesk-after-precheck-provisional.jsonl",
            0,
            source,
        );
        assert_eq!(probe.attach(request, false), channel);
        assert_eq!(probe.spawns.load(Relaxed), 0);
        assert_eq!(
            active_watcher_owner_for_tmux(&shared, &tmux_name),
            Some(channel)
        );
        assert_eq!(
            shared.tmux_watchers.len(),
            1,
            "retry must preserve one watcher"
        );
        let watcher = shared
            .tmux_watchers
            .get(&channel)
            .expect("handoff owner remains");
        assert!(Arc::ptr_eq(&watcher.cancel, &cancel));
        assert!(Arc::ptr_eq(&watcher.paused, &paused));
        assert!(Arc::ptr_eq(&watcher.pause_epoch, &pause_epoch));
        assert!(!watcher.cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(watcher.tmux_session_name, tmux_name);
        assert_eq!(watcher.output_path, runtime_path);
        assert!(
            !watcher.paused.load(std::sync::atomic::Ordering::Relaxed),
            "{source}: retry after owner precheck must preserve the completed handoff's unpaused state"
        );
        assert_eq!(
            watcher
                .pause_epoch
                .load(std::sync::atomic::Ordering::Relaxed),
            epoch_before,
            "{source}: deferred retry must not begin another turn's pause epoch"
        );
    }

    #[tokio::test]
    async fn message_retry_after_precheck_preserves_handoff_incarnation() {
        assert_retry_after_precheck_preserves_handoff("turn_start_message");
    }

    #[tokio::test(start_paused = true)]
    async fn cold_start_retry_does_not_repause_existing_live_handoff_watcher() {
        let shared = super::super::super::super::make_shared_data_for_tests();
        let channel = serenity::ChannelId::new(1485506232256168201);
        let tmux_name = format!(
            "AgentDesk-claude-cold-start-active-owner-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        let output_path = "/tmp/agentdesk-cold-start-active-owner-output.jsonl";

        let probe = WatcherProbe::new(&tmux_name, false);
        let request = test_attach_request(
            &shared,
            &ProviderKind::Claude,
            channel,
            &tmux_name,
            output_path,
            0,
            "turn_start_headless",
        );
        let owner = probe.attach(request, true);

        assert_eq!(owner, channel);
        assert!(
            !shared.tmux_watchers.contains_key(&channel),
            "cold-start attach must not create a dead-pane watcher immediately"
        );
        assert!(pending_for_test(channel, &tmux_name));

        let active = test_watcher_handle(&tmux_name, output_path, false);
        let paused_flag = active.paused.clone();
        let claim = tmux::claim_or_reuse_watcher(
            &shared.tmux_watchers,
            channel,
            active,
            &ProviderKind::Claude,
            "unit-test-tmux-ready-handoff",
        );
        assert_eq!(claim.owner_channel_id(), channel);
        assert!(!paused_flag.load(std::sync::atomic::Ordering::Relaxed));

        retry_at(Instant::now() + Duration::from_secs(1)).await;
        assert!(!pending_for_test(channel, &tmux_name));
        assert_eq!(probe.checks.load(Relaxed), 1);
        assert_eq!(probe.spawns.load(Relaxed), 0);

        assert!(
            !paused_flag.load(std::sync::atomic::Ordering::Relaxed),
            "stale cold-start retry must not pause a watcher already unpaused by turn bridge handoff"
        );
    }
}

#[cfg(all(test, unix))]
#[path = "watchdog_host_tests.rs"]
mod host_tests;
