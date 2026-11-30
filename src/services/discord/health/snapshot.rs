use poise::serenity_prelude::ChannelId;
use serde::Serialize;

// #5942 r4: the relay-verdict operand assembly lives in a child module so this
// file — a registered `shrink` giant (#5447) — does not grow to carry it. The
// gate here replaces the per-item `#[cfg(unix)]` the four moved items carried.
#[cfg(unix)]
mod relay_probe;
// The per-channel assembly lives in a child so this registered giant does not grow.
pub(super) mod health_observation;

use super::liveness_authority::CaptureCoordinateObservation;
use super::mailbox::MailboxHealthSnapshot;
use super::provider_probe::{self, ProviderHealthSnapshot};
// #5071 T4-B6: `health::reachability` is `#[cfg(unix)]` (see the `mod` decl in
// `health.rs`), so the composition wiring built on it — this import,
// `composite_governs_polarity`, `observe_relay_verdict`, the
// `RelayVerdictReport` published on the mailbox entry, and
// `apply_relay_verdict_polarity` — carries the same gate. Windows keeps the
// pre-B6 snapshot: no composed verdict, no polarity from one.
#[cfg(unix)]
use super::reachability::composite::{
    RelayVerdict, RelayVerdictProbe, RelayVerdictReport, apply_relay_verdict_polarity,
    observe_relay_verdict, relay_verdict_source,
};
#[cfg(unix)]
use super::reachability::idle_unobserved;
#[cfg(unix)]
use super::reachability::verdict::ReachabilityVerdict;
use super::redaction;
#[cfg(unix)]
use super::session_enrichment::ExecutorWitness;
use super::session_enrichment::{HealthSnapshotOptions, SessionEnrichment};
use super::transcript_binding_stall::{self, resolve_bound_selector};
use super::unpaired_active_token::{self, RelayHealthBuildInput, build_relay_health_snapshot};
use super::{BotTokenReloadScopes, HealthRegistry, bot_token_reload_scopes};
use crate::services::discord::relay_health::{
    DurableFrontierObservation, RelayActiveTurn, RelayHealthSnapshot, RelayStallState,
};
use crate::services::discord::{self, SharedData};
use crate::services::provider::ProviderKind;
#[cfg(unix)]
use health_observation::PolaritySinks;
#[cfg(unix)]
use relay_probe::{
    detail_executor_witness, o_owned_output_channels, reachability_ledger_operand_exists,
    relay_verdict_probe_operands,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthStatus {
    Healthy,
    Degraded,
    Unhealthy,
}

/// #964 / #1133: per-channel watcher + relay state surfaced via
/// `GET /api/channels/:id/watcher-state`.
///
/// #1133 enriched the read-only response with operational diagnostics:
/// inflight timing/IDs (PII-free), `tmux_session_alive` (PID check),
/// `has_pending_queue`, and `mailbox_active_user_msg_id`. All new fields
/// are scalar (no message text, no user IDs, no transcripts) so the
/// response remains safe for non-privileged operator dashboards.
#[derive(Clone, Serialize)]
pub struct WatcherStateSnapshot {
    pub provider: String,
    pub attached: bool,
    pub tmux_session: Option<String>,
    /// #1170: Channel that owns the tmux-keyed watcher slot. Usually this is
    /// the requested channel; when a duplicate attach reuses an existing
    /// watcher, diagnostics can still show which channel owns the live relay.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watcher_owner_channel_id: Option<u64>,
    pub last_relay_offset: u64,
    /// #5943: the DURABLE half of #5071's pair, which a restart cannot zero.
    #[serde(skip)]
    pub(in crate::services::discord) durable_frontier: DurableFrontierObservation,
    pub inflight_state_present: bool,
    pub last_relay_ts_ms: i64,
    /// Current tmux output JSONL length when an inflight `output_path` is known.
    /// `null` means the endpoint could not identify a capture file.
    pub last_capture_offset: Option<u64>,
    #[serde(skip)]
    pub(in crate::services::discord) capture_coordinate: CaptureCoordinateObservation,
    /// Bytes present in the capture file but not yet confirmed as relayed.
    /// `null` when `last_capture_offset` is unknown.
    pub unread_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "super::TailObservation::is_unmeasured")]
    pub(in crate::services::discord) tail_observation: super::TailObservation,
    /// True when a live tmux-backed turn appears detached/cross-owned or its
    /// capture file diverges from relay telemetry after
    /// `WATCHER_STATE_DESYNC_STALE_MS`. Never-relayed turns use the inflight
    /// `started_at` timestamp as the stale anchor.
    pub desynced: bool,
    /// Process-local watcher reattach/reconnect count for this channel.
    pub reconnect_count: u64,
    /// #1133: Persisted `started_at` from the inflight JSON
    /// (`YYYY-MM-DD HH:MM:SS` localtime). `None` when no inflight is on disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inflight_started_at: Option<String>,
    /// #1133: Persisted `updated_at` from the inflight JSON. Updated on each
    /// streaming chunk; large skew vs wall clock indicates a stuck turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inflight_updated_at: Option<String>,
    /// #1133: Discord message ID that originated the inflight turn. `None`
    /// when no inflight is on disk; `Some(0)` is filtered to `None` because
    /// rebind-origin inflights use placeholder IDs that do not identify a
    /// real user-authored message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inflight_user_msg_id: Option<u64>,
    /// #1133: Currently streaming Discord message ID for the inflight turn.
    /// Same zero-filtering as `inflight_user_msg_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inflight_current_msg_id: Option<u64>,
    /// #1133: `true` when `tmux::has_session` confirms the tmux session in
    /// `tmux_session` is alive, `false` when the session is gone, `None`
    /// when no `tmux_session` was known to probe. Backed by a
    /// `tmux has-session` shell-out so the check reflects real PID liveness.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmux_session_alive: Option<bool>,
    /// #1133: `true` when the per-channel mailbox has at least one queued
    /// intervention waiting for the active turn to finish.
    pub has_pending_queue: bool,
    /// #1133: Discord message ID currently held by the mailbox as the
    /// active-turn anchor (`active_user_message_id`). `None` when the
    /// mailbox is idle (no active turn).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mailbox_active_user_msg_id: Option<u64>,
    /// Internal episode identity captured with the active message ID. It is
    /// intentionally excluded from operator JSON and only authorizes repair.
    #[serde(skip)]
    pub(in crate::services::discord) mailbox_active_turn_nonce: Option<String>,
    /// #4408 phase-2 (I1): the transcript path the dcserver actually binds its
    /// relay tail to. Resolved with per-field precedence — a live inflight row's
    /// persisted `output_path` wins; otherwise the in-memory tmux runtime
    /// binding's `relay_output_path` (a sync single-shot lookup, never held
    /// across an await). Lets the out-of-band watchdog compare the server's
    /// asserted selector (B) against its own growth-aware transcript pick (F).
    /// `null`/absent means neither source is known, so the watchdog fails closed
    /// instead of alarming on an unknown bind. See `resolve_bound_selector`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_output_path: Option<String>,
    /// #4408 phase-2 (I1): the provider session the bound transcript belongs to,
    /// resolved from the inflight row's `session_id` first, else the runtime
    /// binding. Read-only; the side-effecting claude-session-id GET (which
    /// advances a watermark) is intentionally never consulted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_session_id: Option<String>,
    /// `"none"`, or why delivery looks stalled: a binding on a transcript that stopped growing,
    /// or for an O-owned channel O's own verdict. See
    /// [`super::transcript_binding_stall::TranscriptBindingStall`].
    pub transcript_binding_stall: &'static str,
    /// #3126: `true` when the in-flight row records a turn whose terminal
    /// assistant response has already been committed
    /// (`InflightTurnState::terminal_delivery_committed`). A row with this set
    /// is a completed turn that is now idle (waiting on a `ScheduleWakeup` /
    /// loop wind-down), NOT a hung provider turn. The stall watchdog uses it as
    /// a false-positive guard so a normally-finished-then-sleeping session is
    /// never force-cleaned as a deadlock.
    pub(in crate::services::discord) inflight_terminal_delivery_committed: bool,
    #[serde(skip)]
    pub(in crate::services::discord) inflight_identity:
        Option<discord::inflight::InflightTurnIdentity>,
    #[serde(skip)]
    pub(in crate::services::discord) inflight_finalizer_turn_id: Option<u64>,
    #[serde(skip)]
    pub(in crate::services::discord) inflight_output_path: Option<String>,
    /// #5464 T5 S5: fresh, read-only ledger verdict computed with this snapshot.
    /// The field stays live in unit-test builds so consumers and the axis-B
    /// observer share one snapshot shape; producer wiring has separate coverage.
    #[cfg(unix)]
    #[serde(skip)]
    pub(in crate::services::discord) reachability_observation: Option<(ReachabilityVerdict, i64)>,
    /// #1455: Pure relay-stall classifier output derived from the nested
    /// relay-health snapshot. Read-only diagnostic; no recovery behavior is
    /// triggered from this value.
    pub(in crate::services::discord) relay_stall_state: RelayStallState,
    /// #1455: Focused relay-health model shared with the detailed health
    /// endpoint and future recovery/UI code.
    pub(in crate::services::discord) relay_health: RelayHealthSnapshot,
}

impl WatcherStateSnapshot {
    #[cfg(unix)]
    pub(in crate::services::discord) fn reachability_observation(
        &self,
    ) -> Option<(&ReachabilityVerdict, i64)> {
        self.reachability_observation
            .as_ref()
            .map(|(verdict, observed_at_ms)| (verdict, *observed_at_ms))
    }
}

impl HealthStatus {
    fn rank(self) -> u8 {
        match self {
            Self::Healthy => 0,
            Self::Degraded => 1,
            Self::Unhealthy => 2,
        }
    }

    pub fn worsen(self, other: Self) -> Self {
        if self.rank() >= other.rank() {
            self
        } else {
            other
        }
    }

    pub fn is_http_ready(self) -> bool {
        matches!(self, Self::Healthy | Self::Degraded)
    }
}

#[derive(Debug, Serialize)]
pub struct DiscordHealthSnapshot {
    status: HealthStatus,
    fully_recovered: bool,
    version: &'static str,
    uptime_secs: u64,
    global_active: usize,
    global_finalizing: usize,
    deferred_hooks: usize,
    queue_depth: usize,
    watcher_count: usize,
    recovery_duration: f64,
    bot_token_reload_scopes: BotTokenReloadScopes,
    degraded_reasons: Vec<String>,
    /// #5942: channels whose reachability ledger outlived every producer that
    /// could resolve it, and which therefore withdrew from the health polarity
    /// instead of pinning the node non-GREEN forever. Beside `degraded_reasons`,
    /// never inside it, and re-projected onto the public `/api/health` body by
    /// `routes::health_api::public_health_json`. How to read it — count the
    /// entries, never test emptiness — is in `relay_probe`'s module doc.
    expired_relay_ledgers: Vec<String>,
    /// Never-observed channels with nothing to relay, named here instead of voting.
    idle_unobserved_relays: Vec<String>,
    /// Providers whose latest restart-marking pass left rows unmarked; beside `degraded_reasons`,
    /// never inside it, because marking runs during every deploy.
    restart_marking_short_passes: Vec<discord::inflight::ShortPass>,
    providers: Vec<ProviderHealthSnapshot>,
    mailboxes: Vec<MailboxHealthSnapshot>,
    /// Mailbox reads that did not answer by the deadline; their channels are not in `mailboxes`
    /// as idle.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    mailbox_observation_failures: Vec<health_observation::MailboxReadFailure>,
}

impl DiscordHealthSnapshot {
    pub fn status(&self) -> HealthStatus {
        self.status
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RelayThreadProofSnapshot {
    pub(super) parent_channel_id: Option<u64>,
    pub(super) thread_channel_id: Option<u64>,
    pub(super) stale_thread_proof: bool,
}

impl RelayThreadProofSnapshot {
    /// #5071 relay-tail S1 (I-4): the OTHER end of this channel's parent/thread
    /// axis, if it has one.
    ///
    /// Either field can hold it — `dispatch.thread_parents` is keyed parent →
    /// thread, so a PARENT resolves its thread through the lookup and a THREAD
    /// resolves its parent through the reverse scan over the values. For a
    /// channel that is one end of one axis exactly one field is populated —
    /// the scope this reader was written for. r2 review (legB P2): nothing
    /// here proves a channel cannot be a key AND a value, so when both are
    /// populated the array order below decides it, taking the THREAD side.
    /// The polled channel itself is filtered out so a self-edge can never
    /// read as an axis.
    fn counterpart_channel_id(&self, polled_channel_id: u64) -> Option<u64> {
        [self.thread_channel_id, self.parent_channel_id]
            .into_iter()
            .flatten()
            .find(|counterpart| *counterpart != polled_channel_id)
    }
}

/// #3631: a rebind-origin inflight row (POST /api/inflight/rebind) is a
/// synthetic origin marker — `turn_id`/`dispatch_id` null, `user_msg_id`/
/// `current_msg_id` 0, `full_response` empty — NOT a real user/agent turn.
/// With no mailbox cancel token there is no live turn, so the channel is idle.
/// The classifier previously fell through to `Foreground`, falsely reporting
/// `active_foreground_stream` and stranding queued messages (they never
/// dispatch because no real turn ever ends to drain the queue). A cancel token
/// present means a real turn HAS since started on the adopted session, so it is
/// genuinely active — only treat it as idle when no cancel token is held.
///
/// Pure seam so the idle decision is unit-testable without constructing a full
/// `InflightTurnState`.
fn rebind_origin_inflight_is_idle(mailbox_has_cancel_token: bool, rebind_origin: bool) -> bool {
    rebind_origin && !mailbox_has_cancel_token
}

fn ownerless_external_input_inflight_is_idle(
    inflight: Option<&discord::inflight::InflightTurnState>,
) -> bool {
    inflight.is_some_and(discord::inflight::ownerless_external_input_inflight_is_stale)
}

fn relay_active_turn_from_inflight(
    mailbox_has_cancel_token: bool,
    inflight: Option<&discord::inflight::InflightTurnState>,
) -> RelayActiveTurn {
    if !mailbox_has_cancel_token && inflight.is_none() {
        return RelayActiveTurn::None;
    }

    // #3631: a rebind-origin row (POST /api/inflight/rebind) is a synthetic
    // origin marker, NOT a real user/agent turn — treat it as idle when there
    // is no live turn. See `rebind_origin_inflight_is_idle`.
    if inflight.is_some_and(|state| {
        rebind_origin_inflight_is_idle(mailbox_has_cancel_token, state.rebind_origin)
    }) {
        return RelayActiveTurn::None;
    }

    // A stale bridge-owned TUI-direct synthetic row has no live relay owner left
    // after a restart. Restart recovery can recreate a mailbox cancel token for
    // the persisted row, but that token is not evidence that the lost bridge
    // tail can still make progress.
    if ownerless_external_input_inflight_is_idle(inflight) {
        return RelayActiveTurn::None;
    }
    if inflight.is_some_and(|state| {
        state.long_running_placeholder_active || state.task_notification_kind.is_some()
    }) {
        RelayActiveTurn::ExplicitBackground
    } else {
        RelayActiveTurn::Foreground
    }
}

fn last_outbound_activity_ms(
    last_relay_ts_ms: i64,
    inflight: Option<&discord::inflight::InflightTurnState>,
) -> Option<i64> {
    if last_relay_ts_ms > 0 {
        return Some(last_relay_ts_ms);
    }
    let inflight = inflight?;
    let has_discord_write_evidence = inflight.current_msg_len > 0
        || inflight.response_sent_offset > 0
        || inflight.last_watcher_relayed_offset.is_some();
    if !has_discord_write_evidence {
        return None;
    }

    discord::inflight::parse_updated_at_unix(&inflight.updated_at)
        .and_then(|seconds| seconds.checked_mul(1000))
}

fn trace_relay_health_classification(
    relay_health: &RelayHealthSnapshot,
    relay_stall_state: RelayStallState,
) {
    if relay_stall_state.should_log_at_debug() {
        tracing::debug!(
            target: "agentdesk::discord::relay_health",
            provider = relay_health.provider.as_str(),
            channel_id = relay_health.channel_id,
            relay_stall_state = relay_stall_state.as_str(),
            queue_depth = relay_health.queue_depth,
            tmux_alive = ?relay_health.tmux_alive,
            desynced = relay_health.desynced,
            pending_thread_proof = relay_health.pending_thread_proof,
            "relay health classified"
        );
    } else {
        tracing::trace!(
            target: "agentdesk::discord::relay_health",
            provider = relay_health.provider.as_str(),
            channel_id = relay_health.channel_id,
            relay_stall_state = relay_stall_state.as_str(),
            queue_depth = relay_health.queue_depth,
            "relay health classified"
        );
    }
}

fn authoritative_tmux_session(
    enriched_session: Option<&str>,
    mailbox_cancel_session: Option<&str>,
) -> Option<String> {
    enriched_session
        .or(mailbox_cancel_session)
        .map(str::to_string)
}

impl HealthRegistry {
    /// #964 / #1133: Snapshot per-channel watcher/relay state for
    /// observability.
    ///
    /// Scans every registered provider and returns the first entry that
    /// knows about this `channel_id`. When no watcher, no relay-coord, no
    /// inflight state, and no mailbox active-turn / queue entry exist,
    /// returns `None` so the handler can emit 404. #1133 widens the
    /// "knows about" criteria to include the mailbox so that a channel
    /// with a queued intervention (but no live tmux yet) still surfaces.
    ///
    /// All new #1133 fields are derived from the same in-memory snapshot
    /// or a single inflight-JSON read (no extra IO per provider). The
    /// `tmux_session_alive` probe shells out to `tmux has-session`; the
    /// call is wrapped in `spawn_blocking` so it never stalls the axum
    /// runtime even if tmux is wedged.
    pub async fn snapshot_watcher_state(&self, channel_id: u64) -> Option<WatcherStateSnapshot> {
        self.snapshot_watcher_state_filtered(channel_id, None).await
    }

    /// #1446 — provider-scoped variant of `snapshot_watcher_state`. Used by
    /// the stall watchdog so a multi-provider deployment that shares a
    /// single Discord channel never has provider B's pass skip cleanup
    /// because provider A happened to be the first registered entry that
    /// "knew" the channel.
    ///
    /// `provider_filter == None` preserves the legacy behaviour
    /// (first-match across all providers).
    pub(crate) async fn snapshot_watcher_state_for_provider(
        &self,
        provider: &ProviderKind,
        channel_id: u64,
    ) -> Option<WatcherStateSnapshot> {
        let channel = ChannelId::new(channel_id);
        match tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.shared_for_provider_on_channel(provider, channel),
        )
        .await
        {
            Ok(Some(shared)) => {
                return watcher_state_snapshot_for_shared(
                    provider.as_str(),
                    shared,
                    channel,
                    self.started_at_unix(),
                )
                .await;
            }
            Ok(None) => {}
            Err(_) => {
                tracing::warn!(
                    provider = provider.as_str(),
                    channel_id,
                    "watcher-state provider/channel runtime resolve timed out; skipping provider scan to preserve channel ownership",
                );
                return None;
            }
        }

        self.snapshot_watcher_state_filtered(channel_id, Some(provider))
            .await
    }

    /// Snapshot a channel against a specific runtime.
    ///
    /// Multi-bot deployments can register several runtimes under the same
    /// provider name. Callers that have already resolved the owning
    /// `SharedData` must not go back through provider-name scanning, because
    /// persisted inflight state is keyed by provider+channel and can make the
    /// first registered runtime look like it owns another bot's channel.
    pub(crate) async fn snapshot_watcher_state_for_shared(
        &self,
        provider: &ProviderKind,
        shared: std::sync::Arc<SharedData>,
        channel_id: u64,
    ) -> Option<WatcherStateSnapshot> {
        watcher_state_snapshot_for_shared(
            provider.as_str(),
            shared,
            ChannelId::new(channel_id),
            self.started_at_unix(),
        )
        .await
    }

    async fn snapshot_watcher_state_filtered(
        &self,
        channel_id: u64,
        provider_filter: Option<&ProviderKind>,
    ) -> Option<WatcherStateSnapshot> {
        let channel = ChannelId::new(channel_id);
        let providers = self.providers.lock().await;
        for entry in providers.iter() {
            if let Some(filter) = provider_filter
                && !entry.name.eq_ignore_ascii_case(filter.as_str())
            {
                continue;
            }
            let provider_kind = ProviderKind::from_str(&entry.name);
            if let Some(snapshot) = watcher_state_snapshot_for_shared(
                provider_kind
                    .as_ref()
                    .map(ProviderKind::as_str)
                    .unwrap_or(entry.name.as_str()),
                entry.shared.clone(),
                channel,
                self.started_at_unix(),
            )
            .await
            {
                return Some(snapshot);
            }
        }
        None
    }
}

async fn watcher_state_snapshot_for_shared(
    provider_name: &str,
    shared: std::sync::Arc<SharedData>,
    channel: ChannelId,
    process_started_at_unix: i64,
) -> Option<WatcherStateSnapshot> {
    let provider_kind = ProviderKind::from_str(provider_name);
    let session = SessionEnrichment::load(&shared, provider_kind.as_ref(), channel).await;
    let mailbox_snapshot = discord::mailbox_snapshot(&shared, channel).await;
    let mailbox_has_cancel_token = mailbox_snapshot.cancel_token.is_some();
    let mailbox_active_user_msg_id =
        redaction::visible_serenity_message_id(mailbox_snapshot.active_user_message_id);
    let has_pending_queue = mailbox_snapshot.queue_depth() > 0;
    let mailbox_engaged =
        mailbox_has_cancel_token || mailbox_active_user_msg_id.is_some() || has_pending_queue;
    let mailbox_cancel_tmux_session = mailbox_snapshot
        .cancel_token
        .as_ref()
        .and_then(|token| token.tmux_session_name());
    // Use one authority for both the probe target and the published identity.
    // The cancel token is the earliest turn-owned tmux proof and can exist
    // before inflight/watcher enrichment. Keeping only the probe fallback would
    // publish `tmux_alive=None` with `tmux_session=None` on a transient probe
    // error, allowing aged orphan cleanup to bypass AgentDesk-name protection.
    let authoritative_tmux_session = authoritative_tmux_session(
        session.tmux_session.as_deref(),
        mailbox_cancel_tmux_session.as_deref(),
    );
    let has_thread_proof = shared.dispatch.thread_parents.contains_key(&channel)
        || shared
            .dispatch
            .thread_parents
            .iter()
            .any(|entry| *entry.value() == channel);
    if !session.attached
        && !session.has_relay_coord
        && !session.inflight_state_present
        && !mailbox_engaged
        && !has_thread_proof
    {
        return None;
    }

    let tmux_session_alive =
        SessionEnrichment::probe_tmux_session_alive(authoritative_tmux_session.as_deref()).await;
    let desynced = session.desynced(tmux_session_alive == Some(true), session.attached);
    let active_turn =
        relay_active_turn_from_inflight(mailbox_has_cancel_token, session.inflight.as_ref());
    let unpaired_active_token_reconfirmed = unpaired_active_token::reconfirm(
        &shared,
        provider_kind.as_ref(),
        channel,
        &mailbox_snapshot,
        session.inflight_state_present,
    )
    .await;
    let (relay_thread_proof, _) = health_observation::relay_thread_proof_for_channel(
        &shared,
        provider_kind.as_ref(),
        channel,
        mailbox_has_cancel_token || session.inflight_state_present || session.attached,
        None,
    )
    .await;
    let relay_health = build_relay_health_snapshot(RelayHealthBuildInput {
        provider: provider_name.to_string(),
        channel_id: channel.get(),
        mailbox_has_cancel_token,
        mailbox_active_user_msg_id,
        mailbox_turn_started_at_ms: mailbox_snapshot
            .turn_started_at
            .map(|started_at| started_at.timestamp_millis()),
        unpaired_active_token_reconfirmed,
        queue_depth: mailbox_snapshot.queue_depth(),
        watcher_attached: session.attached,
        watcher_attached_stale: session.watcher_attached_stale,
        watcher_owner_channel_id: session.watcher_owner_channel_id,
        tmux_session: authoritative_tmux_session.clone(),
        tmux_alive: tmux_session_alive,
        bridge_inflight_present: session.inflight_state_present,
        bridge_current_msg_id: session.inflight_current_msg_id(),
        watcher_owns_live_relay: session.watcher_owns_live_relay(),
        last_relay_ts_ms: session.last_relay_ts_ms,
        last_relay_offset: session.last_relay_offset,
        last_capture_offset: session.last_capture_offset,
        unread_bytes: session.unread_bytes,
        desynced,
        thread_proof: relay_thread_proof,
        active_turn,
        last_outbound_activity_ms: last_outbound_activity_ms(
            session.last_relay_ts_ms,
            session.inflight.as_ref(),
        ),
    });
    let relay_stall_state = transcript_binding_stall::classify_relay_stall(&relay_health);
    trace_relay_health_classification(&relay_health, relay_stall_state);
    // #4408 phase-2 (I1): resolve the relay tail's bound transcript/session. The
    // runtime binding is a sync single-shot lookup (its Mutex guard is released
    // inside the call and never held across the awaits above/below), so this adds
    // no `await_holding_lock` allow.
    let tmux_runtime_binding = authoritative_tmux_session
        .as_deref()
        .and_then(crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session);
    let (bound_output_path, bound_session_id) = resolve_bound_selector(
        session
            .inflight
            .as_ref()
            .and_then(|state| state.output_path.as_deref()),
        session
            .inflight
            .as_ref()
            .and_then(|state| state.session_id.as_deref()),
        tmux_runtime_binding.as_ref(),
    );
    let transcript_binding_stall = transcript_binding_stall::resolve_transcript_binding_stall(
        provider_name,
        authoritative_tmux_session.as_deref(),
        bound_output_path.as_deref(),
        bound_session_id.as_deref(),
        session.attached,
        tmux_session_alive,
        transcript_binding_stall::TurnFacts::new(channel.get(), &mailbox_snapshot, &session),
    );
    // #5071 T4-B4 (4987 S4): compare the row's transcript coordinate against the
    // registry's independently resolved one by FILE IDENTITY. Does NOT replace
    // T4-B0's path-string record in `SessionEnrichment`, untouched and already
    // fired for this poll; on a split the two coexist until a follow-up retires
    // B0's. Descriptive only — no verdict, no classifier, no recovery here (T4-B6
    // owns composition). Unix-gated with reachability: identity is `(dev, ino)`.
    #[cfg(unix)]
    super::reachability::divergence::observe_row_coordinate_divergence(
        provider_name,
        channel.get(),
        session
            .inflight
            .as_ref()
            .and_then(|state| state.output_path.as_deref()),
        session.watcher_output_path.as_deref(),
    );
    #[cfg(unix)]
    let reachability_observation = provider_kind.as_ref().and_then(|provider| {
        if !reachability_ledger_operand_exists(provider, channel.get()) {
            return None;
        }
        let operands = relay_verdict_probe_operands(
            detail_executor_witness(tmux_session_alive, authoritative_tmux_session.as_deref()),
            &relay_health,
            process_started_at_unix,
        );
        Some((
            observe_relay_verdict(RelayVerdictProbe {
                provider: Some(provider),
                channel_id: channel.get(),
                row_output_path: session
                    .inflight
                    .as_ref()
                    .and_then(|state| state.output_path.as_deref()),
                registry_output_path: session.watcher_output_path.as_deref(),
                pane_idle_confirmed: operands.pane_idle_confirmed,
                rowless_turn: operands.rowless_turn,
                placeholder_present: operands.placeholder_present,
                executor: operands.executor,
                now_epoch_ms: operands.now_epoch_ms,
                process_started_at_epoch_ms: operands.process_started_at_epoch_ms,
            })
            .in_band()
            .clone(),
            operands.now_epoch_ms.min(i64::MAX as u64) as i64,
        ))
    });
    Some(WatcherStateSnapshot {
        provider: provider_name.to_string(),
        attached: session.attached,
        tmux_session: authoritative_tmux_session,
        watcher_owner_channel_id: session.watcher_owner_channel_id,
        last_relay_offset: session.last_relay_offset,
        durable_frontier: session.frontier_provenance.durable_observation,
        inflight_state_present: session.inflight_state_present,
        last_relay_ts_ms: session.last_relay_ts_ms,
        last_capture_offset: session.last_capture_offset,
        capture_coordinate: session.capture_coordinate.clone(),
        unread_bytes: session.unread_bytes,
        tail_observation: session.tail_observation,
        desynced,
        reconnect_count: session.reconnect_count,
        inflight_started_at: session.inflight_started_at(),
        inflight_updated_at: session.inflight_updated_at(),
        inflight_user_msg_id: session.inflight_user_msg_id(),
        inflight_current_msg_id: session.inflight_current_msg_id(),
        tmux_session_alive,
        has_pending_queue,
        mailbox_active_user_msg_id,
        mailbox_active_turn_nonce: mailbox_snapshot.active_turn_nonce.clone(),
        bound_output_path,
        bound_session_id,
        transcript_binding_stall: transcript_binding_stall.as_str(),
        inflight_terminal_delivery_committed: session.inflight_terminal_delivery_committed(),
        inflight_identity: session
            .inflight
            .as_ref()
            .map(discord::inflight::InflightTurnIdentity::from_state),
        inflight_finalizer_turn_id: session
            .inflight
            .as_ref()
            .map(|state| state.effective_finalizer_turn_id()),
        inflight_output_path: session
            .inflight
            .as_ref()
            .and_then(|state| state.output_path.clone()),
        #[cfg(unix)]
        reachability_observation,
        relay_stall_state,
        relay_health,
    })
}

/// The channel's paired thread and parent as `dispatch.thread_parents` records them.
fn thread_pair(shared: &SharedData, channel_id: ChannelId) -> (Option<u64>, Option<u64>) {
    let thread_channel_id = shared
        .dispatch
        .thread_parents
        .get(&channel_id)
        .map(|entry| entry.value().get());
    let parent_channel_id = shared
        .dispatch
        .thread_parents
        .iter()
        .find_map(|entry| (*entry.value() == channel_id).then_some(entry.key().get()));
    (thread_channel_id, parent_channel_id)
}

/// What one channel's relay verdict is composed from.
#[cfg(unix)]
struct ChannelVerdictInput<'a> {
    registry: &'a HealthRegistry,
    provider: &'a str,
    provider_kind: Option<&'a ProviderKind>,
    channel: ChannelId,
    session: &'a SessionEnrichment,
    mailbox: &'a crate::services::turn_orchestrator::ChannelMailboxSnapshot,
    relay_health: &'a RelayHealthSnapshot,
    executor_witness: ExecutorWitness,
    governs: bool,
}

/// One channel's composed relay verdict; the channel pass only carries it to the detail payload.
#[cfg(unix)]
struct ChannelRelayVerdict {
    verdict: RelayVerdict,
    idle: bool,
    governs: bool,
}

#[cfg(unix)]
impl ChannelRelayVerdict {
    fn compose(input: ChannelVerdictInput<'_>, sinks: &mut PolaritySinks<'_>) -> Self {
        let ChannelVerdictInput {
            registry,
            provider,
            provider_kind,
            channel,
            session,
            mailbox,
            relay_health,
            executor_witness,
            governs,
        } = input;
        // #5071 T4-B6 (4987 §4.3/§4.4): compose the relay verdict from
        // the durable T4-B2c ledger, the T4-B3 receipt projection and
        // the T4-B5 sidecar. Whether it may also change polarity is the
        // `RelayVerdictSource` switch, read once per poll below. The
        // row's `output_path` is passed to the divergence comparison
        // only; nothing here resolves or tails through it.
        //
        // The health poll's `tmux_present` witness is intentionally
        // weaker than the recovery snapshot's has-session probe, and
        // weaker again once the shared observation budget is spent
        // (`session_enrichment::witness_tmux_session_within`). The
        // explicit helper operand
        // keeps that difference visible instead of silently forking the
        // remaining inputs.
        let operands = relay_verdict_probe_operands(
            executor_witness,
            relay_health,
            registry.started_at_unix(),
        );
        let verdict = observe_relay_verdict(RelayVerdictProbe {
            provider: provider_kind,
            channel_id: channel.get(),
            row_output_path: session
                .inflight
                .as_ref()
                .and_then(|state| state.output_path.as_deref()),
            registry_output_path: session.watcher_output_path.as_deref(),
            pane_idle_confirmed: operands.pane_idle_confirmed,
            rowless_turn: operands.rowless_turn,
            placeholder_present: operands.placeholder_present,
            executor: operands.executor,
            now_epoch_ms: operands.now_epoch_ms,
            process_started_at_epoch_ms: operands.process_started_at_epoch_ms,
        });
        let idle = idle_unobserved::quiescent(session, mailbox, executor_witness, relay_health);
        apply_relay_verdict_polarity(governs, idle, &verdict, provider, channel.get(), sinks);
        Self {
            verdict,
            idle,
            governs,
        }
    }

    fn report(&self) -> RelayVerdictReport {
        idle_unobserved::report(&self.verdict, self.governs, self.idle)
    }
}

/// Build the detailed health check snapshot for authenticated/local diagnostics.
pub async fn build_health_snapshot(registry: &HealthRegistry) -> DiscordHealthSnapshot {
    build_health_snapshot_with_options(registry, HealthSnapshotOptions::new(true)).await
}

/// Build the public health check snapshot without the detail-only payload.
pub async fn build_public_health_snapshot(registry: &HealthRegistry) -> DiscordHealthSnapshot {
    build_health_snapshot_with_options(registry, HealthSnapshotOptions::new(false)).await
}

pub(super) async fn build_health_snapshot_with_options(
    registry: &HealthRegistry,
    options: HealthSnapshotOptions,
) -> DiscordHealthSnapshot {
    let deadline = health_observation::snapshot_deadline();
    let HealthSnapshotOptions {
        include_mailbox_details,
        mut tmux,
    } = options;
    let uptime_secs = registry.started_at.elapsed().as_secs();
    let version = env!("CARGO_PKG_VERSION");

    let providers = registry.provider_entries_snapshot().await;
    let mut provider_entries = Vec::new();
    let mut degraded_reasons = Vec::new();
    // #5942: expired reachability ledgers are published here instead of in
    // `degraded_reasons`. Separate vector, not a bool or a count: the entry
    // names the channel whose ledger outlived its producer, which is what an
    // operator needs to see the set growing.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let (mut expired_relay_ledgers, mut idle_unobserved_relays) = (Vec::new(), Vec::new());
    let mut status = HealthStatus::Healthy;
    let mut fully_recovered = !providers.is_empty();
    let mut deferred_hooks = 0usize;
    let mut queue_depth = 0usize;
    let mut watcher_count = 0usize;
    let mut recovery_duration = 0.0f64;
    let mut mailbox_entries = Vec::new();
    let mut read_failures = Vec::new();
    let mut provider_active_turns = 0usize;
    // Read the authority switch once per snapshot. Structural polarity is a
    // no-op, so the public build skips channel observation entirely (#5736).
    #[cfg(unix)]
    let composite_governs_polarity = relay_verdict_source().governs_health_polarity();
    #[cfg(unix)]
    let o_owned_channels = o_owned_output_channels();
    #[cfg(unix)]
    let observe_channels = include_mailbox_details || composite_governs_polarity;
    #[cfg(not(unix))]
    let observe_channels = include_mailbox_details;

    if providers.is_empty() {
        degraded_reasons.push("no_providers_registered".to_string());
        status = HealthStatus::Unhealthy;
        fully_recovered = false;
    }

    let first_reads = health_observation::first_reads(&providers, deadline).await;
    for (entry, observations) in providers.iter().zip(&first_reads) {
        let provider_probe = provider_probe::probe_provider(entry, observations);

        deferred_hooks += provider_probe.deferred_hooks;
        queue_depth += provider_probe.queue_depth;
        watcher_count += provider_probe.watcher_count;
        recovery_duration = recovery_duration.max(provider_probe.recovery_duration);
        let provider_kind = ProviderKind::from_str(&entry.name);
        health_observation::record_first_read_failures(
            &entry.name,
            observations,
            &mut read_failures,
        );
        let observed_mailboxes = observe_channels
            .then_some(&provider_probe.mailbox_snapshots)
            .into_iter()
            .flatten();
        health_observation::channel_entries(
            health_observation::ChannelPass {
                registry,
                entry,
                provider_kind: &provider_kind,
                include_mailbox_details,
                #[cfg(unix)]
                composite_governs_polarity,
                #[cfg(unix)]
                o_owned_channels: &o_owned_channels,
                deadline,
            },
            observed_mailboxes,
            &mut tmux,
            health_observation::Sinks {
                #[cfg(unix)]
                polarity: PolaritySinks {
                    degraded_reasons: &mut degraded_reasons,
                    expired_relay_ledgers: &mut expired_relay_ledgers,
                    idle_unobserved_relays: &mut idle_unobserved_relays,
                    status: &mut status,
                },
                mailbox_entries: &mut mailbox_entries,
                read_failures: &mut read_failures,
            },
        )
        .await;

        status = status.worsen(provider_probe.status);
        if !provider_probe.fully_recovered {
            fully_recovered = false;
        }
        provider_active_turns =
            provider_active_turns.saturating_add(count_active_turns(&provider_probe));
        degraded_reasons.extend(provider_probe.degraded_reasons);
        provider_entries.push(provider_probe.snapshot);
    }

    health_observation::degrade_on_read_failures(
        &mut read_failures,
        &mut status,
        &mut degraded_reasons,
    );
    let global_active = if let Some(p) = providers.first() {
        p.shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::Relaxed)
    } else {
        0
    };
    let global_finalizing = if let Some(p) = providers.first() {
        p.shared
            .restart
            .global_finalizing
            .load(std::sync::atomic::Ordering::Relaxed)
    } else {
        0
    };
    let (global_active, global_counter_degraded_reason) =
        observe_global_active_invariant(global_active, provider_active_turns, global_finalizing);
    if let Some(reason) = global_counter_degraded_reason {
        // The ONLY degraded reason this can produce now is a pathological
        // wraparound/out-of-bounds read (`global_active_counter_out_of_bounds`).
        // Routine in-band drift between the (non-atomic, sequentially collected)
        // mailbox snapshot and the atomic read is OBSERVE-ONLY — it is reported
        // via a debug-level trace inside the detector but never degrades health
        // and never panics, because that drift is reachable in normal operation
        // (see the detector docs). A wraparound, by contrast, is genuinely
        // unreachable under the saturating-decrement floor (#2934), so we still
        // surface it as degraded for operator visibility.
        status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.push(reason);
    }
    for reason in crate::services::tui_o::alarm::health_reasons() {
        status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.push(reason);
    }
    for reason in super::channel_home_seed::health_reasons(registry).await {
        status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.push(reason);
    }

    DiscordHealthSnapshot {
        status,
        fully_recovered,
        version,
        uptime_secs,
        global_active,
        global_finalizing,
        deferred_hooks,
        queue_depth,
        watcher_count,
        recovery_duration,
        bot_token_reload_scopes: bot_token_reload_scopes(),
        degraded_reasons,
        expired_relay_ledgers,
        idle_unobserved_relays,
        restart_marking_short_passes: discord::inflight::short_passes(),
        providers: provider_entries,
        mailboxes: tmux.with_process_presence(mailbox_entries).await,
        mailbox_observation_failures: read_failures,
    }
}

fn count_active_turns(provider_probe: &provider_probe::ProviderProbe) -> usize {
    provider_probe
        .mailbox_snapshots
        .values()
        .filter(|snapshot| snapshot.cancel_token.is_some())
        .count()
}

/// Observe the `global_active` invariant instead of silently papering over it
/// (#3019, sub-issue of #3016).
///
/// HISTORY: this used to be `normalize_global_active_counter`, a SILENT
/// post-hoc band-aid that, on any wrapped/out-of-bounds reading, quietly
/// substituted the snapshot-observed `provider_active_turns` for the real
/// atomic so health snapshots never surfaced the drift. That clamp existed
/// precisely because there was no single authoritative writer: multiple
/// `fetch_add`/`fetch_sub` sites drifted (#2934) and the clamp hid it.
///
/// NOW the counter has a single increment authority
/// ([`increment_global_active`](crate::services::discord::increment_global_active))
/// and a single saturating decrement authority
/// ([`saturating_decrement_global_active`](crate::services::discord::saturating_decrement_global_active)),
/// each fired +1/-1 IFF the matching mailbox slot actually
/// activated/finished. The #3019 deliverable is that we now report the REAL
/// atomic `global_active` instead of the masked-over observed count.
///
/// WHY IN-BAND DRIFT IS OBSERVE-ONLY (codex review): the health snapshot is NOT
/// an atomic view. It reads each mailbox actor SEQUENTIALLY to derive
/// `provider_active_turns`, then reads the `global_active` atomic afterward.
/// Nothing serializes channel transitions against that collection, so multiple
/// channels can legitimately start/finish in the window between those reads.
/// Worse, the turn dispatchers (`headless_turn.rs`, `intake_turn.rs`) acquire
/// the mailbox slot BEFORE they increment `global_active`, so within that window
/// two concurrent normal starts produce a drift greater than 1. A fixed
/// tolerance therefore cannot distinguish a real counter bug from a benign,
/// reachable-in-normal-operation snapshot race. Treating such drift as a
/// `degraded` reason — or, worse, a `debug_assert` panic — produced FALSE
/// POSITIVES and flaky CI on a perfectly healthy relay.
///
/// So in-band drift is now OBSERVE-ONLY: we always report the real atomic value
/// and, when it disagrees with the (non-atomic) observed count, emit at most a
/// debug-level trace as a metric. No degraded health, no panic.
///
/// The wraparound floor still matters for DISPLAY safety: although the
/// saturating decrement floor (#2934) prevents a writer from wrapping 0 →
/// `usize::MAX`, if a wrapped value is ever observed we clamp the DISPLAY to
/// `provider_active_turns` so a single garbage reading does not poison the
/// snapshot. That path is genuinely unreachable under the single-authority
/// invariant, so — unlike in-band drift — it still surfaces a degraded reason
/// for operator visibility. It is a clamp for display safety, never a silent
/// drift-masking path.
///
/// This is the PURE detector (return value is easily unit-testable).
pub(super) fn observe_global_active_invariant(
    raw_global_active: usize,
    provider_active_turns: usize,
    global_finalizing: usize,
) -> (usize, Option<String>) {
    // A reading at/above this threshold can only be a wraparound/garbage value;
    // the single-authority saturating decrement floor (#2934) means a healthy
    // writer can never produce it.
    const WRAPPED_COUNTER_THRESHOLD: usize = usize::MAX / 2;

    if raw_global_active >= WRAPPED_COUNTER_THRESHOLD {
        // Pathological: should be unreachable now that decrement saturates at 0.
        // Make it LOUD and clamp the DISPLAY only (never silently).
        tracing::error!(
            target: "agentdesk::global_active",
            raw = raw_global_active,
            provider_active_turns,
            global_finalizing,
            "global_active wrapped/out-of-bounds (invariant violation, clamping display)"
        );
        return (
            provider_active_turns,
            Some(format!(
                "global_active_counter_out_of_bounds:raw={raw_global_active}:provider_active_turns={provider_active_turns}:global_finalizing={global_finalizing}"
            )),
        );
    }

    // In-band reading: always report the REAL atomic. Any disagreement with the
    // observed mailbox count is a benign, reachable snapshot race (the snapshot
    // is non-atomic and slots are acquired before the counter is incremented),
    // so it is OBSERVE-ONLY: at most a debug-level metric trace, never a
    // degraded reason and never a panic.
    let drift = raw_global_active.abs_diff(provider_active_turns);
    if drift > 0 {
        tracing::debug!(
            target: "agentdesk::global_active",
            global_active = raw_global_active,
            provider_active_turns,
            global_finalizing,
            drift,
            "global_active vs observed mailbox snapshot drift (observe-only; benign snapshot race)"
        );
    }

    (raw_global_active, None)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    use super::{
        HealthRegistry, authoritative_tmux_session, build_health_snapshot,
        build_public_health_snapshot, rebind_origin_inflight_is_idle,
        relay_active_turn_from_inflight, resolve_bound_selector,
    };
    // #5071 T4-B6: the polarity tests below name the `#[cfg(unix)]` reachability
    // tree, so they are gated with the seam they exercise. `HealthStatus` rides
    // the same gate because those tests are its only readers here.
    #[cfg(unix)]
    use super::{
        HealthStatus, PolaritySinks, detail_executor_witness, relay_verdict_probe_operands,
    };
    #[cfg(unix)]
    use crate::config::RelayVerdictSource;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    #[cfg(unix)]
    use crate::services::discord::health::reachability::composite::{
        RelayVerdict, apply_relay_verdict_polarity,
    };
    #[cfg(unix)]
    use crate::services::discord::health::reachability::composite::{
        RowlessTurn, compose_relay_verdict, set_relay_verdict_source_for_tests,
    };
    #[cfg(unix)]
    use crate::services::discord::health::reachability::external_verdict::ExternalRelayVerdict;
    #[cfg(unix)]
    use crate::services::discord::health::reachability::verdict::{
        ReachabilityUnknownReason, ReachabilityVerdict,
    };
    #[cfg(unix)]
    use crate::services::discord::health::session_enrichment::{
        ExecutorWitness, HealthProbeRuntime, TmuxObservationBudget,
    };
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::discord::relay_health::{RelayActiveTurn, RelayHealthSnapshot};
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::tui_prompt_dedupe::TuiRuntimeBinding;
    use chrono::TimeZone;

    const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";
    static NEXT_ABSENT_MAILBOX_CHANNEL: AtomicU64 = AtomicU64::new(9_406_800_000_000);

    struct EnvGuard;

    /// The idle relay-health fixture the probe-operand tests share.
    ///
    /// Extracted in #5942 r3 so the `pane_idle_confirmed` seam is exercised
    /// from ONE shape: two tests asserting that seam against two different
    /// fixtures could disagree about which of them is the interesting one.
    #[cfg(unix)]
    fn idle_relay_health_for_probe_operands() -> RelayHealthSnapshot {
        RelayHealthSnapshot {
            provider: "codex".to_string(),
            channel_id: 54_640,
            active_turn: RelayActiveTurn::None,
            tmux_session: None,
            tmux_alive: None,
            watcher_attached: false,
            watcher_attached_stale: false,
            watcher_owner_channel_id: None,
            watcher_owns_live_relay: false,
            bridge_inflight_present: false,
            bridge_current_msg_id: None,
            mailbox_has_cancel_token: false,
            mailbox_active_user_msg_id: None,
            mailbox_turn_started_at_ms: None,
            mailbox_turn_age_secs: None,
            queue_depth: 0,
            pending_discord_callback_msg_id: Some(7),
            pending_thread_proof: false,
            parent_channel_id: None,
            thread_channel_id: None,
            last_relay_ts_ms: None,
            last_relay_age_secs: None,
            last_outbound_activity_ms: None,
            last_capture_offset: None,
            last_relay_offset: 0,
            unread_bytes: None,
            desynced: false,
            stale_thread_proof: false,
            unpaired_active_token_reconfirmed: false,
        }
    }

    #[cfg(unix)]
    #[test]
    fn relay_verdict_probe_operands_preserve_process_start_and_pane_semantics() {
        let relay_health = idle_relay_health_for_probe_operands();
        let operands =
            relay_verdict_probe_operands(ExecutorWitness::Present, &relay_health, 1_725_000_123);
        assert_eq!(operands.process_started_at_epoch_ms, 1_725_000_123_000);
        assert!(operands.pane_idle_confirmed);
        // Derived from the snapshot now; this idle one holds no token.
        assert_eq!(operands.rowless_turn, RowlessTurn::None);
        assert!(operands.placeholder_present);
        assert!(
            !relay_verdict_probe_operands(ExecutorWitness::Absent, &relay_health, 1)
                .pane_idle_confirmed
        );
        assert_eq!(operands.executor, ExecutorWitness::Present);
        assert_eq!(
            relay_verdict_probe_operands(ExecutorWitness::Unwitnessed, &relay_health, 1).executor,
            ExecutorWitness::Unwitnessed,
            "an unwitnessed probe must not be flattened into an absence"
        );
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
        }
    }

    /// The retired relay-authority observation blocks stay off both registry
    /// snapshot builds. The standalone `/health` assembly point (no registry)
    /// is a separate attachment site, covered instead by
    /// `retired_observation_blocks_are_absent_from_both_health_response_arms`
    /// in `server::routes::health_api`.
    #[tokio::test]
    async fn retired_observation_blocks_are_absent_from_registry_health_snapshots() {
        let registry = HealthRegistry::new();
        let public = serde_json::to_value(build_public_health_snapshot(&registry).await)
            .expect("serialize public snapshot");
        let detail = serde_json::to_value(build_health_snapshot(&registry).await)
            .expect("serialize detail snapshot");
        for (build, json) in [("public", &public), ("detail", &detail)] {
            for key in [
                "relay_authority_observation",
                "relay_authority_rollout",
                "axis_b_observation",
            ] {
                assert!(json.get(key).is_none(), "{build} health publishes {key}");
            }
        }
    }

    /// A ledger that exists and does not parse: an idle channel's verdict stays a voting `Unknown`.
    #[cfg(unix)]
    fn write_unreadable_ledger(provider: &ProviderKind, channel: u64) {
        use crate::services::discord::health::reachability::ledger::ledger_path;

        let path = ledger_path(provider, channel).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{").unwrap();
    }

    /// #5736: the summary build answers the relay-verdict axis instead of
    /// skipping it.
    ///
    /// `GET /api/health` reported `healthy` with an empty `degraded_reasons` at
    /// the same instant `GET /api/health/detail` reported `degraded` with two
    /// `relay_verdict_unknown_*` reasons, because the polarity pass sat inside
    /// the `include_mailbox_details` block. The summary's `healthy` did not mean
    /// "nothing is degraded", it meant "this axis was never looked at" — and it
    /// is the summary that every monitor polls, so the miss was fail-open.
    ///
    /// Both halves matter. The verdict polarity must be identical across the two
    /// builds, and the detail-only payload (mailbox entries)
    /// must still stay off the public allowlist: this raises the judgement, not
    /// the evidence behind it. (The relay-authority observation blocks this
    /// comment used to name here were retired in T6-2.)
    ///
    /// Driven from a `#[test]` on a current-thread runtime rather than
    /// `#[tokio::test]`: `lock_test_env()`'s guard pins the process-wide
    /// `AGENTDESK_ROOT_DIR` for the whole fixture, so it cannot be dropped
    /// before the two snapshot builds, and holding it across their `.await`s
    /// inside an `async fn` is exactly what `clippy::await_holding_lock` names.
    /// Owning the guard OUTSIDE the async block keeps the env pinned without an
    /// `#[allow]` — the same shape `health_api.rs`'s
    /// `discord_bot_token_reload_router_reports_success_without_exposing_tokens`
    /// uses for its env-guarded router test.
    #[cfg(unix)]
    #[test]
    fn summary_and_detail_agree_on_the_composite_relay_verdict_polarity() {
        fn verdict_reasons(reasons: &[String]) -> Vec<String> {
            reasons
                .iter()
                .filter(|reason| reason.starts_with("relay_verdict_"))
                .cloned()
                .collect()
        }

        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().expect("temp runtime root");
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(async {
            let registry = HealthRegistry::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            registry
                .register(ProviderKind::Codex.as_str().to_string(), shared.clone())
                .await;
            // A mailbox with no cancel token is what puts the channel into
            // `provider_probe`'s snapshots, so the per-channel loop runs for it. Its
            // unreadable ledger keeps the composed verdict a voting `Unknown`.
            let channel = ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            shared.mailboxes.handle(channel);
            write_unreadable_ledger(&ProviderKind::Codex, channel.get());

            let detail = build_health_snapshot(&registry).await;
            let public = build_public_health_snapshot(&registry).await;

            let detail_reasons = verdict_reasons(&detail.degraded_reasons);
            let expected_suffix = format!("_{}_{}", ProviderKind::Codex.as_str(), channel.get());
            assert!(
                detail_reasons
                    .iter()
                    .any(|reason| reason.ends_with(&expected_suffix)),
                "fixture must produce a non-green verdict on the detail build: {:?}",
                detail.degraded_reasons
            );
            assert_eq!(
                verdict_reasons(&public.degraded_reasons),
                detail_reasons,
                "the summary build must carry the same relay-verdict reasons as the detail build"
            );
            assert_eq!(
                public.status, detail.status,
                "the summary build must not report a healthier status than the detail build"
            );

            assert!(
                public.mailboxes.is_empty(),
                "detail-only mailbox entries must stay off the public surface"
            );
            let public_json = serde_json::to_value(public).expect("serialize public snapshot");
            assert!(
                public_json.get("axis_b_observation").is_none(),
                "the retired axis_b_observation block must never resurface"
            );
        });
    }

    /// An idle channel nothing ever observed leaves both builds' degraded reasons and is named
    /// beside them; a turn on it brings its vote back.
    #[cfg(unix)]
    #[test]
    fn an_idle_unobserved_channel_is_named_beside_the_degraded_reasons() {
        use crate::services::discord::host_teardown_gate::test_support::nameless_turn;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        runtime.block_on(async {
            let registry = HealthRegistry::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            registry.register("claude".into(), shared.clone()).await;
            let idle = ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            shared.mailboxes.handle(idle);
            let entry = format!("relay_verdict_unknown_claude_{idle}");
            for turn in [false, true] {
                if turn {
                    nameless_turn(&shared, idle).await;
                }
                let detail = build_health_snapshot(&registry).await;
                let public = build_public_health_snapshot(&registry).await;
                for built in [&detail, &public] {
                    assert_eq!(built.degraded_reasons.contains(&entry), turn);
                    assert_eq!(built.idle_unobserved_relays.contains(&entry), !turn);
                }
                let shown = &detail.mailboxes[0].reachability;
                assert_eq!(shown.health_polarity_abstained, !turn);
            }
        });
    }

    /// Whether `channel`'s verdict votes on the detail and public builds, tmux answering `presence`.
    #[cfg(unix)]
    async fn votes(
        registry: &HealthRegistry,
        channel: ChannelId,
        presence: crate::services::platform::tmux::SessionPresence,
    ) -> [bool; 2] {
        let mut votes = [false; 2];
        for (vote, include_mailbox_details) in votes.iter_mut().zip([true, false]) {
            let options = super::HealthSnapshotOptions {
                include_mailbox_details,
                tmux: TmuxObservationBudget::answering(presence),
            };
            let json = HealthRegistry::owner_evidence_scope(async {
                let built = super::build_health_snapshot_with_options(registry, options).await;
                let json = serde_json::to_value(&built).expect("snapshot json");
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
                HealthRegistry::settle_owner_evidence(built.status, json, deadline).await
            });
            let (_, json) = json.await;
            let entry = serde_json::json!(format!("relay_verdict_unknown_claude_{channel}"));
            let names = |field: &str| json[field].as_array().unwrap().contains(&entry);
            *vote = names("degraded_reasons");
            assert_eq!(names("idle_unobserved_relays"), !*vote);
        }
        votes
    }

    /// An owner binding outlives its watcher, so an idle channel keeps its vote until the session
    /// is witnessed absent.
    #[cfg(unix)]
    #[test]
    fn an_owner_only_executor_keeps_an_idle_unobserved_channels_vote() {
        use crate::services::platform::tmux::SessionPresence::{Missing, Present, ProbeFailed};

        let _root = crate::config::TestRuntimeRootGuard::new();
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        runtime.block_on(async {
            let registry = HealthRegistry::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            registry.register("claude".into(), shared.clone()).await;
            let idle = ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            shared.mailboxes.handle(idle);
            let name = format!("AgentDesk-claude-owner-only-{idle}");
            let owners = &shared.tmux_watchers;
            assert!(owners.retain_owner_during_session_rebind(&name, idle));
            assert_eq!(votes(&registry, idle, Present).await, [true; 2]);
            assert_eq!(votes(&registry, idle, ProbeFailed).await, [true; 2]);
            assert_eq!(votes(&registry, idle, Missing).await, [false; 2]);
        });
    }

    /// A provider whose idle, unobserved channel still owns `sessions` without a watcher.
    #[cfg(unix)]
    async fn owner_only(registry: &HealthRegistry, sessions: &[&str]) -> ChannelId {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
        shared.mailboxes.handle(channel);
        for session in sessions {
            let owners = &shared.tmux_watchers;
            assert!(owners.retain_owner_during_session_rebind(session, channel));
        }
        registry.register("claude".into(), shared).await;
        channel
    }

    /// A build over the fake tmux, whose sessions answer by the prefix of their name.
    #[cfg(unix)]
    async fn built_over(
        runtime: &HealthProbeRuntime,
        registry: &HealthRegistry,
    ) -> super::DiscordHealthSnapshot {
        let options = super::HealthSnapshotOptions {
            include_mailbox_details: true,
            tmux: TmuxObservationBudget::with(runtime.clone(), std::time::Duration::from_secs(2)),
        };
        super::build_health_snapshot_with_options(registry, options).await
    }

    /// An owner binding whose tmux hangs costs the next provider's reads nothing: no probe of it
    /// runs until every existing read has ended.
    #[cfg(unix)]
    #[test]
    fn a_hung_owner_binding_leaves_the_next_providers_reads_alone() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        runtime.block_on(async {
            let probes = HealthProbeRuntime::over_fake_tmux(4, false);
            let registry = HealthRegistry::new();
            let owner = owner_only(&registry, &["hold-owner"]).await;
            let next = crate::services::discord::make_shared_data_for_tests();
            let parent =
                ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            let thread =
                ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            for channel in [parent, thread] {
                next.mailboxes.handle(channel);
            }
            next.dispatch.thread_parents.insert(parent, thread);
            registry.register("codex".into(), next).await;

            let built = built_over(&probes, &registry).await;

            assert!(
                built.mailbox_observation_failures.is_empty(),
                "an owner probe cut the next provider's reads"
            );
            assert_eq!(
                probes.admitted_and_spawned(),
                (0, 0),
                "an owner probe ran before every existing read had ended"
            );
            let vote = format!("relay_verdict_unknown_claude_{owner}");
            assert!(built.degraded_reasons.contains(&vote));
        });
    }

    /// One absent owner does not speak for the next, nor does a check the deadline cut; a vote that
    /// is withdrawn takes the degradation only it caused.
    #[cfg(unix)]
    #[test]
    fn every_owner_binding_must_be_witnessed_absent_before_the_deadline() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        let (degraded, healthy) = (HealthStatus::Degraded, HealthStatus::Healthy);
        for (second, millis, other, settled) in [
            ("slowpid-present", 10_000, None, (1, degraded)),
            ("unknown-failed", 10_000, None, (1, degraded)),
            ("hold-unanswered", 500, None, (1, degraded)),
            ("gone-too", 10_000, None, (0, healthy)),
            ("gone-too", 10_000, Some("other"), (1, degraded)),
        ] {
            let case = HealthRegistry::owner_evidence_scope(async {
                let probes = HealthProbeRuntime::over_fake_tmux(4, false);
                let registry = HealthRegistry::new();
                let owner = owner_only(&registry, &["gone-first", second]).await;
                built_over(&probes, &registry).await;
                let vote = format!("relay_verdict_unknown_claude_{owner}");
                let reasons: Vec<_> = std::iter::once(vote.as_str()).chain(other).collect();
                let json = serde_json::json!({"degraded_reasons": reasons});
                let deadline =
                    tokio::time::Instant::now() + std::time::Duration::from_millis(millis);
                HealthRegistry::settle_owner_evidence(degraded, json, deadline).await
            });
            let (status, json) = runtime.block_on(case);
            let left = json["degraded_reasons"].as_array().unwrap().len();
            assert_eq!((left, status), settled, "{second} {other:?}");
        }
    }

    /// An in-flight row that cannot be read is not an absent one.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_inflight_row_keeps_an_idle_unobserved_channels_vote() {
        use crate::services::discord::inflight::{inflight_runtime_root, inflight_state_path};
        use crate::services::platform::tmux::SessionPresence::Missing;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        runtime.block_on(async {
            let registry = HealthRegistry::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            registry.register("claude".into(), shared.clone()).await;
            let idle = ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            shared.mailboxes.handle(idle);
            let root = inflight_runtime_root().expect("inflight runtime root");
            let path = inflight_state_path(&root, &ProviderKind::Claude, idle.get());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{").unwrap();
            assert_eq!(votes(&registry, idle, Missing).await, [true; 2]);
            std::fs::remove_file(&path).unwrap();
            assert_eq!(votes(&registry, idle, Missing).await, [false; 2]);
        });
    }

    /// O posts an owned channel's body, so no Legacy receipt covers it: the composed verdict stays
    /// published there but must not degrade health. A channel released to Legacy keeps it.
    #[cfg(unix)]
    #[test]
    fn an_o_owned_channel_keeps_the_legacy_relay_verdict_off_health() {
        use crate::services::tui_o::cutover::{boot_ownership, test_override};

        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().expect("temp runtime root");
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let owned = NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed);
        let released = NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed);
        let tui = RuntimeHandoffKind::ClaudeTui;
        let _boot = test_override::force_candidates(&[(owned, tui), (released, tui)]);
        for (channel, _, candidate) in boot_ownership() {
            let candidate = candidate.expect("selected channel on the home");
            if channel == owned {
                assert!(candidate.confirm_store_for_test());
            } else {
                candidate.release_for_test(channel);
            }
        }

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(async {
                let registry = HealthRegistry::new();
                let shared = crate::services::discord::make_shared_data_for_tests();
                let provider = ProviderKind::Claude.as_str();
                registry
                    .register(provider.to_string(), shared.clone())
                    .await;
                shared.mailboxes.handle(ChannelId::new(owned));
                shared.mailboxes.handle(ChannelId::new(released));
                for channel in [owned, released] {
                    write_unreadable_ledger(&ProviderKind::Claude, channel);
                }

                let detail = build_health_snapshot(&registry).await;
                let public = build_public_health_snapshot(&registry).await;
                for (build, reasons) in [
                    ("detail", &detail.degraded_reasons),
                    ("public", &public.degraded_reasons),
                ] {
                    let verdict_for = |channel: u64| {
                        let suffix = format!("_{provider}_{channel}");
                        reasons
                            .iter()
                            .any(|r| r.starts_with("relay_verdict_") && r.ends_with(&suffix))
                    };
                    assert!(
                        !verdict_for(owned),
                        "{build}: O channel degraded: {reasons:?}"
                    );
                    assert!(
                        verdict_for(released),
                        "{build}: released channel lost: {reasons:?}"
                    );
                }
                let owned_entry = detail
                    .mailboxes
                    .iter()
                    .find(|entry| entry.channel_id == owned)
                    .expect("the O channel's verdict stays published");
                assert!(!owned_entry.reachability.governs_health_polarity);
                assert_ne!(owned_entry.reachability.verdict, "reachable");
            });
    }

    /// An O-owned channel raises no reason naming it on either build, its Legacy ledger unreadable.
    #[cfg(unix)]
    #[test]
    fn a_ledger_open_channel_raises_no_legacy_reason() {
        use crate::services::tui_o::cutover::{boot_ownership, test_override};

        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().expect("temp runtime root");
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let owned = NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed);
        let _boot = test_override::force_candidates(&[(owned, RuntimeHandoffKind::ClaudeTui)]);
        for (channel, _, candidate) in boot_ownership() {
            if channel == owned {
                assert!(
                    candidate
                        .expect("selected channel")
                        .confirm_store_for_test()
                );
            }
        }

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(async {
                let registry = HealthRegistry::new();
                let shared = crate::services::discord::make_shared_data_for_tests();
                let provider = ProviderKind::Claude.as_str();
                registry
                    .register(provider.to_string(), shared.clone())
                    .await;
                shared.mailboxes.handle(ChannelId::new(owned));
                write_unreadable_ledger(&ProviderKind::Claude, owned);

                let detail = build_health_snapshot(&registry).await;
                let public = build_public_health_snapshot(&registry).await;
                for reasons in [&detail.degraded_reasons, &public.degraded_reasons] {
                    let names_owned = |r: &String| r.contains(&owned.to_string());
                    assert!(!reasons.iter().any(names_owned), "{reasons:?}");
                }
            });
    }

    /// #5736 r2: a health poll OBSERVES the in-flight row, it does not rewrite it.
    ///
    /// `SessionEnrichment::load` reached `inflight::load_inflight_state`, whose
    /// finalizer backfill takes a timeout-less file lock and PERSISTS the row it
    /// read. Hoisting the polarity pass put that write behind an UNAUTHENTICATED
    /// `GET /api/health`: every poll gave a legacy row a fresh `updated_at`, and
    /// `inflight::rebind_reap` reads `updated_at` as evidence the row is still
    /// advancing — so merely looking at a stalled turn made it look alive.
    ///
    /// Byte equality covers `updated_at`, the save generation and
    /// `finalizer_turn_id` at once. Both builds are checked: the detail path is
    /// a diagnostic too and carried the same write.
    #[cfg(unix)]
    #[test]
    fn a_health_poll_leaves_a_legacy_inflight_row_byte_identical() {
        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().expect("temp runtime root");
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(async {
                let provider = ProviderKind::Codex;
                let channel =
                    ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
                let state = crate::services::discord::inflight::InflightTurnState::new(
                    provider.clone(),
                    channel.get(),
                    None,
                    5_736_000_000_000_001,
                    5_736_000_000_000_002,
                    5_736_000_000_000_003,
                    "#5736 legacy inflight row fixture".to_string(),
                    None,
                    None,
                    None,
                    None,
                    0,
                );
                crate::services::discord::inflight::save_inflight_state(&state)
                    .expect("persist inflight fixture");
                let root = crate::services::discord::inflight::inflight_runtime_root()
                    .expect("inflight runtime root");
                let path = crate::services::discord::inflight::inflight_state_path(
                    &root,
                    &provider,
                    channel.get(),
                );

                // Clear the finalizer id the writer resolved. That is exactly the
                // shape `parse_inflight_state_content_with_finalizer_backfill`
                // reports as needing a rewrite, and `user_msg_id` being non-zero
                // is what guarantees the resolved id differs from the stored 0.
                let saved: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(&path).expect("read fixture"))
                        .expect("fixture row is JSON");
                assert_ne!(
                    saved["user_msg_id"],
                    serde_json::json!(0),
                    "the fixture must resolve a non-zero finalizer id"
                );
                assert_ne!(
                    saved["finalizer_turn_id"],
                    serde_json::json!(0),
                    "the writer must have stamped a finalizer id to strip"
                );
                let mut legacy_row = saved;
                legacy_row["finalizer_turn_id"] = serde_json::json!(0);
                let legacy =
                    serde_json::to_string_pretty(&legacy_row).expect("serialize legacy row");
                std::fs::write(&path, &legacy).expect("write legacy row");

                let registry = HealthRegistry::new();
                let shared = crate::services::discord::make_shared_data_for_tests();
                registry
                    .register(provider.as_str().to_string(), shared.clone())
                    .await;
                shared.mailboxes.handle(channel);

                let public = build_public_health_snapshot(&registry).await;
                assert_eq!(
                    std::fs::read_to_string(&path).expect("re-read row after public poll"),
                    legacy,
                    "an unauthenticated health poll must not rewrite the row it observed"
                );
                assert!(
                    public.mailboxes.is_empty(),
                    "the public build still publishes no mailbox payload"
                );

                let _detail = build_health_snapshot(&registry).await;
                assert_eq!(
                    std::fs::read_to_string(&path).expect("re-read row after detail poll"),
                    legacy,
                    "the detail poll is a diagnostic too and must not rewrite the row either"
                );
            });
    }

    #[cfg(unix)]
    const POLARITY_PROVIDER: &str = "claude";
    #[cfg(unix)]
    const POLARITY_CHANNEL: u64 = 4_987_000_000_071;

    /// An `Unknown{TranscriptUnresolved}` composed with a sidecar that said
    /// nothing: 4987 §4.1's "an unobservable relay is not a healthy one", and
    /// the plainest verdict that does not permit health.
    #[cfg(unix)]
    fn not_green() -> RelayVerdict {
        let composed = compose_relay_verdict(
            ReachabilityVerdict::unknown(ReachabilityUnknownReason::TranscriptUnresolved, 0),
            ExternalRelayVerdict::Unknown,
        );
        assert!(!composed.permits_health());
        composed
    }

    /// #5071 T4-B6: the switch's one effect, locked from both sides.
    ///
    /// The same verdict is pushed through `apply_relay_verdict_polarity` in both
    /// modes and only `Composite` may move the snapshot. Dropping the
    /// `composite_governs_polarity` conjunct makes the `Structural` half fail —
    /// which is the mutation the r1 review ran green against every gate before
    /// this test existed.
    #[cfg(unix)]
    #[test]
    fn only_composite_mode_degrades_the_snapshot_for_a_non_green_relay_verdict() {
        let verdict = not_green();

        let mut composite_reasons = Vec::new();
        let mut composite_status = HealthStatus::Healthy;
        apply_relay_verdict_polarity(
            true,
            false,
            &verdict,
            POLARITY_PROVIDER,
            POLARITY_CHANNEL,
            &mut PolaritySinks::for_test(
                &mut composite_reasons,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut composite_status,
            ),
        );
        assert_eq!(
            composite_reasons,
            vec![format!(
                "relay_verdict_unknown_{POLARITY_PROVIDER}_{POLARITY_CHANNEL}"
            )],
            "Composite must name the non-green channel in the degraded reasons"
        );
        assert_eq!(composite_status, HealthStatus::Degraded);

        let mut shadow_reasons = Vec::new();
        let mut shadow_status = HealthStatus::Healthy;
        apply_relay_verdict_polarity(
            false,
            false,
            &verdict,
            POLARITY_PROVIDER,
            POLARITY_CHANNEL,
            &mut PolaritySinks::for_test(
                &mut shadow_reasons,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut shadow_status,
            ),
        );
        assert!(
            shadow_reasons.is_empty(),
            "Structural is a shadow: the same verdict must move no reason, got {shadow_reasons:?}"
        );
        assert_eq!(shadow_status, HealthStatus::Healthy);
    }

    /// The other direction of the same conditional: `Composite` degrades on a
    /// verdict that does NOT permit health, so a verdict that does must leave
    /// the snapshot alone. Without this, inverting the `permits_health` test
    /// still passes the case above.
    #[cfg(unix)]
    #[test]
    fn a_green_relay_verdict_degrades_the_snapshot_in_neither_mode() {
        let green =
            compose_relay_verdict(ReachabilityVerdict::Reachable, ExternalRelayVerdict::NoLoss);
        assert!(green.permits_health());

        for composite_governs_polarity in [false, true] {
            let mut reasons = Vec::new();
            let mut status = HealthStatus::Healthy;
            apply_relay_verdict_polarity(
                composite_governs_polarity,
                false,
                &green,
                POLARITY_PROVIDER,
                POLARITY_CHANNEL,
                &mut PolaritySinks::for_test(
                    &mut reasons,
                    &mut Vec::new(),
                    &mut Vec::new(),
                    &mut status,
                ),
            );
            assert!(
                reasons.is_empty(),
                "a health-permitting verdict degraded nothing to report, got {reasons:?}"
            );
            assert_eq!(status, HealthStatus::Healthy);
        }
    }

    #[cfg(unix)]
    #[test]
    fn exact_unreachable_verdict_reaches_the_polarity_boundary() {
        let unreachable = compose_relay_verdict(
            ReachabilityVerdict::Unreachable {
                oldest_unsatisfied_age_secs: 900,
                uncovered_ranges: 4,
            },
            ExternalRelayVerdict::NoLoss,
        );
        assert!(!unreachable.permits_health());

        for (composite_governs_polarity, expected_status) in [
            (false, HealthStatus::Healthy),
            (true, HealthStatus::Degraded),
        ] {
            let mut reasons = Vec::new();
            let mut status = HealthStatus::Healthy;
            apply_relay_verdict_polarity(
                composite_governs_polarity,
                false,
                &unreachable,
                POLARITY_PROVIDER,
                POLARITY_CHANNEL,
                &mut PolaritySinks::for_test(
                    &mut reasons,
                    &mut Vec::new(),
                    &mut Vec::new(),
                    &mut status,
                ),
            );
            assert_eq!(status, expected_status);
            assert_eq!(reasons.is_empty(), !composite_governs_polarity);
        }
    }

    /// #5942: an expired reachability ledger is recorded and does NOT degrade.
    ///
    /// The seam-level lock for the fix. Both halves are load bearing: the
    /// `degraded_reasons`/`status` half is the saturation the issue reported,
    /// and the `expired` half is why this is not just "stop reporting it" — the
    /// channel is still named, under its own key, so a growing set stays
    /// visible to a monitor reading only the public payload.
    #[cfg(unix)]
    #[test]
    fn an_expired_relay_verdict_is_recorded_without_degrading_the_snapshot() {
        let expired = compose_relay_verdict(
            ReachabilityVerdict::Expired {
                unobserved_for_secs: 4_200,
            },
            ExternalRelayVerdict::Unknown,
        );
        assert!(!expired.permits_health(), "expiry is not a health claim");

        let mut reasons = Vec::new();
        let mut expired_ledgers = Vec::new();
        let mut status = HealthStatus::Healthy;
        apply_relay_verdict_polarity(
            true,
            false,
            &expired,
            POLARITY_PROVIDER,
            POLARITY_CHANNEL,
            &mut PolaritySinks::for_test(
                &mut reasons,
                &mut expired_ledgers,
                &mut Vec::new(),
                &mut status,
            ),
        );
        assert!(
            reasons.is_empty(),
            "an expired ledger must not saturate the degraded reasons, got {reasons:?}"
        );
        assert_eq!(status, HealthStatus::Healthy);
        assert_eq!(
            expired_ledgers,
            vec![format!(
                "relay_verdict_expired_{POLARITY_PROVIDER}_{POLARITY_CHANNEL}"
            )],
            "the expired channel must still be named on the payload"
        );

        // Shadow mode records nothing at all, exactly as it does for a degraded
        // verdict: the §5.1 switch gates the whole seam, not just the worsen.
        let mut shadow_reasons = Vec::new();
        let mut shadow_expired = Vec::new();
        let mut shadow_status = HealthStatus::Healthy;
        apply_relay_verdict_polarity(
            false,
            false,
            &expired,
            POLARITY_PROVIDER,
            POLARITY_CHANNEL,
            &mut PolaritySinks::for_test(
                &mut shadow_reasons,
                &mut shadow_expired,
                &mut Vec::new(),
                &mut shadow_status,
            ),
        );
        assert!(shadow_reasons.is_empty());
        assert!(shadow_expired.is_empty());
        assert_eq!(shadow_status, HealthStatus::Healthy);
    }

    /// #5942 r3 (P1-B): "we could not check" must never satisfy the alive gate.
    ///
    /// `relay_verdict_probe_operands` turns the executor witness into
    /// `pane_idle_confirmed`, which `transcript_liveness` reads as 4987 §-1.4's
    /// second alive witness. Relaxing the `Present`-only test to "not `Absent`"
    /// passes every other test in the suite, and under it a channel whose tmux
    /// probe merely FAILED composes to `Reachable` once its obligations are
    /// clear — a probe fault laundered into a green health verdict. The whole
    /// point of the three-valued witness is that this seam exists; this is the
    /// assertion that holds it.
    #[cfg(unix)]
    #[test]
    fn an_unwitnessed_executor_never_confirms_the_pane_idle_witness() {
        let relay_health = idle_relay_health_for_probe_operands();
        for (witness, expected) in [
            (ExecutorWitness::Present, true),
            (ExecutorWitness::Absent, false),
            (ExecutorWitness::Unwitnessed, false),
        ] {
            let operands = relay_verdict_probe_operands(witness, &relay_health, 1_725_000_123);
            assert_eq!(
                operands.pane_idle_confirmed, expected,
                "{witness:?} produced the wrong pane-idle witness"
            );
            assert_eq!(
                operands.executor, witness,
                "the witness must survive intact"
            );
        }
    }

    /// #5942 r2 (P1-4) / r4 (P2-2): the two health paths' probe contract, both
    /// halves, with the divergences ENUMERATED rather than promised.
    ///
    /// The AGREEMENT half is the one the TTL depends on — neither path may
    /// manufacture an `Absent` out of a probe that did not answer, because
    /// `Absent` is the only value that expires a ledger. That agreement holds
    /// INSIDE the probe, which is what the name says.
    ///
    /// r3's version of this doc claimed "if someone adds a THIRD divergence it
    /// fails too". That was false, and r4's review found the third divergence
    /// already present: a BLANK session name. `tmux::session_presence` rejects
    /// it as `ProbeFailed` (`platform/tmux.rs`'s `is_blank_session_name` guard)
    /// and so the aggregate reads `Unwitnessed`, while `tmux::pane_liveness`
    /// rejects the same name as `DeadOrAbsent`, which reaches
    /// `detail_executor_witness` as `Some(false)` and reads `Absent`. It is
    /// asserted below instead of denied, and a FOURTH divergence still would
    /// not fail this test — no enumeration of examples can prove exhaustion, so
    /// the doc no longer claims it does.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_two_health_paths_agree_inside_the_probe_and_diverge_on_the_wedge_the_budget_and_the_blank_name()
     {
        use crate::services::discord::health::session_enrichment::TmuxObservationBudget;
        use crate::services::discord::health::session_enrichment::witness_tmux_session_within;
        use crate::services::platform::tmux::SessionPresence;

        // Agreement: a probe that could not answer withholds the witness on
        // both paths, so neither can expire a ledger on a broken tmux.
        let mut budget = TmuxObservationBudget::answering(SessionPresence::ProbeFailed);
        assert_eq!(
            witness_tmux_session_within(Some("wedged"), &mut budget).await,
            ExecutorWitness::Unwitnessed,
            "aggregate path must withhold on a probe fault"
        );
        assert_eq!(
            // `PaneLiveness::ProbeError` reaches this function as `None` with a
            // session name present.
            detail_executor_witness(None, Some("wedged")),
            ExecutorWitness::Unwitnessed,
            "detail path must withhold on a probe fault"
        );

        // Agreement: a clean negative is a positive absence on both.
        let mut budget = TmuxObservationBudget::answering(SessionPresence::Missing);
        assert_eq!(
            witness_tmux_session_within(Some("gone"), &mut budget).await,
            ExecutorWitness::Absent
        );
        assert_eq!(
            detail_executor_witness(Some(false), Some("gone")),
            ExecutorWitness::Absent
        );

        // Agreement: no tmux binding at all is an absence, not a fault.
        assert_eq!(detail_executor_witness(None, None), ExecutorWitness::Absent);

        // Divergence 1: the dead-pane wedge. `session_presence` says the session
        // is there; `pane_liveness` says nothing is running in it.
        let mut budget = TmuxObservationBudget::answering(SessionPresence::Present);
        assert_eq!(
            witness_tmux_session_within(Some("wedge"), &mut budget).await,
            ExecutorWitness::Present,
            "the aggregate path asks whether the SESSION exists"
        );
        assert_eq!(
            detail_executor_witness(Some(false), Some("wedge")),
            ExecutorWitness::Absent,
            "the detail path asks whether a PANE is live"
        );

        // Divergence 2 (r3, P2-7): the shared probe budget. Only the aggregate
        // path is charged against it (#5736 keeps detail-only work off it), so
        // an exhausted budget withholds the aggregate witness while the detail
        // one answers normally. The r2 test name promised agreement on "probe
        // faults" and this case is why that promise had to be narrowed to what
        // the assertions above actually cover: they agree on faults INSIDE the
        // probe, not on the budget that decides whether a probe runs.
        let mut budget = TmuxObservationBudget::exhausted();
        assert_eq!(
            witness_tmux_session_within(Some("named"), &mut budget).await,
            ExecutorWitness::Unwitnessed
        );
        assert_eq!(
            detail_executor_witness(Some(true), Some("named")),
            ExecutorWitness::Present,
            "the detail path is not charged against the shared budget"
        );

        // Divergence 3 (r4, P2-2): a BLANK session name. Both probes reject it
        // before they reach tmux, and they disagree about what the rejection
        // MEANS: `session_presence` calls it a probe fault, `pane_liveness`
        // calls it a clean negative. The aggregate therefore refuses to expire
        // and the detail would. It costs nothing today — the detail path
        // publishes no expiry, only the warrant abstention — but r3's doc
        // asserted this case could not exist, so it is asserted here instead.
        let mut budget = TmuxObservationBudget::answering(SessionPresence::ProbeFailed);
        assert_eq!(
            witness_tmux_session_within(Some("   "), &mut budget).await,
            ExecutorWitness::Unwitnessed,
            "the aggregate path reads a blank name as a probe fault"
        );
        assert_eq!(
            // `PaneLiveness::DeadOrAbsent` reaches this function as `Some(false)`.
            detail_executor_witness(Some(false), Some("   ")),
            ExecutorWitness::Absent,
            "the detail path reads the same blank name as a clean negative"
        );
    }

    /// #5942 r4 (P1-2): the SERIALIZER keeps the key on both snapshot builds.
    ///
    /// r2 titled this "actually on the wire" and said an external monitor
    /// polling `/api/health` was the consumer. Both claims were false. This
    /// test serializes the STRUCT BUILDER, two layers below the wire, and
    /// `routes::health_api::public_health_json` is an explicit allowlist that
    /// did not name the field — so `/api/health` published nothing at all while
    /// this stayed green, and the three routine channels #5942 withdraws from
    /// `degraded_reasons` simply vanished from the credential-free surface. r4
    /// added that projection and pinned the wire where the wire lives:
    /// `public_health_json_carries_the_expired_relay_ledgers_onto_the_summary`
    /// and `summary_and_detail_routes_agree_on_expired_relay_ledgers`.
    ///
    /// What remains here is the layer this module CAN see, and it is still load
    /// bearing precisely because those route tests cannot see it: a
    /// `#[serde(skip)]` or a `skip_serializing_if = "Vec::is_empty"` on the
    /// field would starve the projection of anything to project, and the route
    /// tests would stay green because the allowlist turns both an absent key
    /// and an empty vector into `[]`.
    #[tokio::test]
    async fn the_expired_ledger_vector_survives_serialization_on_every_snapshot_build() {
        let registry = HealthRegistry::new();
        for (build, value) in [
            (
                "public",
                serde_json::to_value(build_public_health_snapshot(&registry).await)
                    .expect("serialize public snapshot"),
            ),
            (
                "detail",
                serde_json::to_value(build_health_snapshot(&registry).await)
                    .expect("serialize detail snapshot"),
            ),
        ] {
            let expired = value
                .get("expired_relay_ledgers")
                .unwrap_or_else(|| panic!("{build} payload dropped expired_relay_ledgers"));
            assert!(
                expired.is_array(),
                "{build}: expired_relay_ledgers must be an array, got {expired}"
            );
            assert!(
                expired.as_array().expect("array").is_empty(),
                "{build}: a registry with no channels must expire nothing"
            );
            // It rides beside `degraded_reasons`, never inside it: a consumer
            // that reads a non-empty `degraded_reasons` as "this node is
            // degraded" must not start seeing expiries again under a new name.
            // (An empty registry is `no_providers_registered`, so the claim is
            // about the expired entries specifically, not about emptiness.)
            let degraded = value
                .get("degraded_reasons")
                .and_then(serde_json::Value::as_array)
                .unwrap_or_else(|| panic!("{build} payload dropped degraded_reasons"));
            assert!(
                !degraded.iter().any(|reason| reason
                    .as_str()
                    .is_some_and(|reason| reason.starts_with("relay_verdict_expired_"))),
                "{build}: expiries must not leak into degraded_reasons, got {degraded:?}"
            );
        }
    }

    /// The worsen is a floor, not an assignment: a snapshot already `Unhealthy`
    /// for an unrelated reason (no providers registered, say) must not be
    /// improved to `Degraded` by a non-green relay verdict landing after it.
    #[cfg(unix)]
    #[test]
    fn a_non_green_relay_verdict_never_improves_an_unhealthy_snapshot() {
        let mut reasons = vec!["no_providers_registered".to_string()];
        let mut status = HealthStatus::Unhealthy;
        apply_relay_verdict_polarity(
            true,
            false,
            &not_green(),
            POLARITY_PROVIDER,
            POLARITY_CHANNEL,
            &mut PolaritySinks::for_test(
                &mut reasons,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut status,
            ),
        );
        assert_eq!(status, HealthStatus::Unhealthy);
        assert_eq!(
            reasons.len(),
            2,
            "the relay reason is added, not substituted"
        );
    }

    /// #3631: a rebind-origin row with NO cancel token is idle (so the channel
    /// is not falsely reported as an active foreground stream and queued
    /// messages can dispatch). A cancel token present (a real turn started on
    /// the adopted session) or a non-rebind-origin row is NOT idle.
    #[test]
    fn rebind_origin_idle_only_without_cancel_token() {
        // rebind-origin + no cancel token → idle.
        assert!(rebind_origin_inflight_is_idle(false, true));
        // rebind-origin + live cancel token → NOT idle (real turn running).
        assert!(!rebind_origin_inflight_is_idle(true, true));
        // not a rebind-origin row → never idle via this seam.
        assert!(!rebind_origin_inflight_is_idle(false, false));
        assert!(!rebind_origin_inflight_is_idle(true, false));
    }

    #[test]
    fn stale_ownerless_external_input_inflight_is_not_foreground_even_with_cancel_token() {
        let now_unix = chrono::Utc::now().timestamp();
        let stale_unix = now_unix
            - (crate::services::discord::inflight::INFLIGHT_STALENESS_THRESHOLD_SECS as i64)
            - 1;
        let stale_updated_at = chrono::Local
            .timestamp_opt(stale_unix, 0)
            .single()
            .expect("valid local time")
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        let state: InflightTurnState = serde_json::from_value(serde_json::json!({
            "version": 9,
            "provider": "codex",
            "channel_id": 42,
            "channel_name": "adk-cdx",
            "request_owner_user_id": 7,
            "user_msg_id": 8,
            "current_msg_id": 0,
            "current_msg_len": 3,
            "user_text": "typed in TUI",
            "source": "text",
            "session_id": null,
            "tmux_session_name": "AgentDesk-codex-adk-cdx",
            "output_path": "/tmp/rollout.jsonl",
            "input_fifo_path": null,
            "last_offset": 0,
            "full_response": "",
            "response_sent_offset": 0,
            "started_at": stale_updated_at,
            "updated_at": stale_updated_at,
            "terminal_delivery_committed": false,
            "relay_owner_kind": "none",
            "turn_source": "external_input",
            "injected_prompt_message_id": 8
        }))
        .expect("deserialize external-input inflight row");

        assert_eq!(
            relay_active_turn_from_inflight(false, Some(&state)),
            RelayActiveTurn::None,
            "stale ownerless TUI-direct synthetic rows must not strand recovery in active_foreground_stream"
        );
        assert_eq!(
            relay_active_turn_from_inflight(true, Some(&state)),
            RelayActiveTurn::None,
            "restart recovery can resurrect a cancel token for the stale row, but not the lost bridge tail"
        );
    }

    /// #5071 relay-tail S2 (r4 review): the tail term's polarity as the LIVE
    /// health path answers it, read off the surface that path publishes.
    ///
    /// The r3 review measured the r2 version of this test evaluating a COPY of
    /// the call site's conjunction, so reverting the call site alone to the
    /// pre-S2 `unread_bytes.unwrap_or(0) == 0` fold left it green. This one
    /// calls `build_health_snapshot` and reads `reachability` off the mailbox
    /// entry, which is where `pane_idle_confirmed` becomes observable from
    /// outside the per-channel loop: it is `observe_relay_verdict`'s third alive
    /// witness, and with a bootstrapped ledger holding no obligation and a
    /// transcript no longer than that ledger's `last_observed_len`,
    /// `transcript_liveness`'s `alive` IS that term — so `reachable` versus
    /// `incarnation_not_alive_no_obligations` on the published surface reports
    /// the conjunction rather than restating it.
    ///
    /// Both channels build the shape the S2 split is about and that a rowless
    /// fixture cannot: a row IS present, so `bridge_inflight_present` is set,
    /// while `active_turn` still reads `None` (#3631 rebind-origin without a
    /// cancel token). They differ in whether that row carries an `output_path`
    /// for the tail measurement to land on — the first entry of the
    /// `seed_runtime` absence enumerated on `idle_witness_tail_is_not_waiting`.
    /// That also moves the descriptive divergence operand (`SameFile` versus
    /// `NoRowCoordinate`), and neither of those two produces an unknown reason,
    /// so the verdict this reads apart is still the alive question alone.
    #[cfg(unix)]
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn call_site_withholds_the_pane_idle_witness_for_an_unmeasured_tail() {
        use crate::services::discord::health::reachability::discovery::TranscriptFileId;
        use crate::services::discord::health::reachability::ledger::{
            LedgerIncarnation, bootstrap_ledger_at, ledger_path,
        };

        fn live_watcher_handle(
            tmux_session_name: &str,
            output_path: &str,
        ) -> crate::services::discord::TmuxWatcherHandle {
            crate::services::discord::TmuxWatcherHandle {
                tmux_session_name: tmux_session_name.to_string(),
                output_path: output_path.to_string(),
                paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                resume_offset: Arc::new(std::sync::Mutex::new(None)),
                cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                pause_epoch: Arc::new(AtomicU64::new(0)),
                turn_delivered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                last_heartbeat_ts_ms: Arc::new(std::sync::atomic::AtomicI64::new(
                    crate::services::discord::tmux_watcher_now_ms(),
                )),
            }
        }

        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().expect("temp runtime root");
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;
        if !crate::services::platform::tmux::is_available() {
            eprintln!("skipping #5071 S2 call-site witness: tmux unavailable");
            return;
        }

        let provider = ProviderKind::Codex;
        let shared = crate::services::discord::make_shared_data_for_tests();
        let registry = HealthRegistry::new();
        registry
            .register(provider.as_str().to_string(), shared.clone())
            .await;

        let mut fixtures = Vec::new();
        for (label, row_carries_output_path) in
            [("measured drained tail", true), ("unmeasured tail", false)]
        {
            let channel =
                ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            // The witness's FIRST conjunct is a real live pane, so this fixture
            // owns one instead of granting the term.
            let tmux_session = format!(
                "AgentDesk-codex-s2r4-{}-{}",
                std::process::id(),
                channel.get()
            );
            let _ = crate::services::platform::tmux::kill_session(
                &tmux_session,
                "#5071 S2 call-site fixture reset",
            );
            assert!(
                crate::services::platform::tmux::create_session(&tmux_session, None, "sleep 60")
                    .expect("start tmux fixture")
                    .status
                    .success(),
                "{label}: the pane-idle witness needs a live pane to be about"
            );

            // The transcript the live watcher tails, which is the one
            // `transcript_liveness` stats. Empty, so its EOF cannot exceed the
            // ledger's `last_observed_len` and the growth half of the alive
            // question answers `false` — leaving `pane_idle_confirmed` as the
            // only thing that can still make the incarnation read alive.
            let transcript = tmp.path().join(format!("s2-r4-{}.jsonl", channel.get()));
            std::fs::write(&transcript, b"").expect("write transcript fixture");
            let transcript = transcript.to_str().expect("utf8 path").to_string();
            shared
                .tmux_watchers
                .insert(channel, live_watcher_handle(&tmux_session, &transcript));

            let mut row = InflightTurnState::new(
                provider.clone(),
                channel.get(),
                None,
                5_071_000_000_002_000,
                5_071_000_000_002_001,
                5_071_000_000_002_002,
                "s2 call-site fixture".to_string(),
                None,
                Some(tmux_session.clone()),
                row_carries_output_path.then(|| transcript.clone()),
                None,
                0,
            );
            // #3631: a rebind-origin row with no cancel token is idle. That is
            // how `active_turn` is `None` while a row is present here.
            row.rebind_origin = true;
            crate::services::discord::inflight::save_inflight_state(&row)
                .expect("persist row fixture");

            // A mailbox with no cancel token: what puts the channel into
            // `provider_probe`'s snapshots, so the per-channel loop runs for it,
            // without giving the row an active turn.
            shared.mailboxes.handle(channel);

            // No obligation and `last_observed_len == 0`: the sweep holds
            // nothing, so `classify_reachability` decides on `alive` alone.
            bootstrap_ledger_at(
                &ledger_path(&provider, channel.get()).expect("ledger path"),
                LedgerIncarnation::new(
                    tmux_session.clone(),
                    0,
                    None,
                    TranscriptFileId { dev: 0, ino: 0 },
                ),
                0,
            )
            .expect("bootstrap ledger fixture");

            fixtures.push((label, channel, tmux_session, row_carries_output_path));
        }

        let health = build_health_snapshot(&registry).await;

        let mut published = Vec::new();
        for (label, channel, _, row_carries_output_path) in &fixtures {
            let entry = health
                .mailboxes
                .iter()
                .find(|entry| entry.channel_id == channel.get())
                .unwrap_or_else(|| panic!("{label}: the fixture channel must reach the snapshot"));
            assert!(
                entry.tmux_present && entry.relay_health.tmux_alive == Some(true),
                "{label}: the fixture pane must be the one the snapshot probed"
            );
            assert!(
                entry.relay_health.bridge_inflight_present,
                "{label}: the fixture row must be the one the snapshot observed"
            );
            assert_eq!(
                entry.relay_health.active_turn,
                RelayActiveTurn::None,
                "{label}: a rebind-origin row without a cancel token must read idle"
            );
            assert_eq!(
                entry.relay_health.unread_bytes,
                row_carries_output_path.then_some(0),
                "{label}: enrichment must derive the tail reading this case is about"
            );
            published.push((
                *label,
                entry.reachability.verdict,
                entry.reachability.reason,
            ));
        }

        for (_, _, tmux_session, _) in &fixtures {
            let _ = crate::services::platform::tmux::kill_session(
                tmux_session,
                "#5071 S2 call-site fixture teardown",
            );
        }

        assert_eq!(
            published,
            vec![
                ("measured drained tail", "reachable", None),
                (
                    "unmeasured tail",
                    "unknown",
                    Some("incarnation_not_alive_no_obligations")
                ),
            ],
            "the live path's witness must survive a measured-empty tail and be withheld for an unmeasured one"
        );
    }

    /// #4408 phase-2 (I1) case 1 (inflight): a live inflight row's persisted
    /// `output_path`/`session_id` are authoritative and win over any runtime
    /// binding, so B reflects the turn's own bind.
    #[test]
    fn bound_selector_prefers_inflight_over_binding() {
        let binding = TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: "/tmp/binding-primary.jsonl".to_string(),
            relay_output_path: Some("/tmp/binding-relay.jsonl".to_string()),
            input_fifo_path: None,
            session_id: Some("binding-session".to_string()),
            last_offset: 0,
            relay_last_offset: None,
        };
        let (bound_output_path, bound_session_id) = resolve_bound_selector(
            Some("/tmp/inflight.jsonl"),
            Some("inflight-session"),
            Some(&binding),
        );
        assert_eq!(bound_output_path.as_deref(), Some("/tmp/inflight.jsonl"));
        assert_eq!(bound_session_id.as_deref(), Some("inflight-session"));
    }

    /// #4408 phase-2 (I1) case 2 (binding-only): with no inflight row the bind
    /// falls back to the in-memory runtime binding's `relay_output_path`/
    /// `session_id`. This is the m5 mutation target — deleting the server-side
    /// binding fallback in `resolve_bound_selector` collapses B to `None` here
    /// and this assertion FAILs.
    #[test]
    fn bound_selector_falls_back_to_runtime_binding() {
        let binding = TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: "/tmp/binding-primary.jsonl".to_string(),
            relay_output_path: Some("/tmp/binding-relay.jsonl".to_string()),
            input_fifo_path: None,
            session_id: Some("binding-session".to_string()),
            last_offset: 0,
            relay_last_offset: None,
        };
        let (bound_output_path, bound_session_id) =
            resolve_bound_selector(None, None, Some(&binding));
        assert_eq!(
            bound_output_path.as_deref(),
            Some("/tmp/binding-relay.jsonl")
        );
        assert_eq!(bound_session_id.as_deref(), Some("binding-session"));
    }

    /// #4408 phase-2 (I1) case 3 (neither): with no inflight row and no runtime
    /// binding both fields are `None`, so `skip_serializing_if` omits them from
    /// the `watcher-state` JSON and the watchdog reads B as absent (fail-closed).
    #[test]
    fn bound_selector_absent_when_no_source_and_omitted_from_json() {
        #[derive(serde::Serialize)]
        struct BoundFieldsProbe {
            #[serde(skip_serializing_if = "Option::is_none")]
            bound_output_path: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            bound_session_id: Option<String>,
        }

        let (bound_output_path, bound_session_id) = resolve_bound_selector(None, None, None);
        assert!(bound_output_path.is_none());
        assert!(bound_session_id.is_none());
        let omitted = serde_json::to_value(BoundFieldsProbe {
            bound_output_path,
            bound_session_id,
        })
        .expect("serialize omitted bound selector");
        assert!(omitted.get("bound_output_path").is_none());
        assert!(omitted.get("bound_session_id").is_none());

        // A resolved value IS emitted under the same attribute (blank-guarded).
        let (bound_output_path, bound_session_id) =
            resolve_bound_selector(Some("/tmp/live.jsonl"), Some("   "), None);
        let emitted = serde_json::to_value(BoundFieldsProbe {
            bound_output_path,
            bound_session_id,
        })
        .expect("serialize present bound selector");
        assert_eq!(
            emitted.get("bound_output_path").and_then(|v| v.as_str()),
            Some("/tmp/live.jsonl")
        );
        // A whitespace-only session id is treated as absent, not an empty bind.
        assert!(emitted.get("bound_session_id").is_none());
    }

    #[test]
    fn enriched_tmux_identity_precedes_mailbox_fallback() {
        assert_eq!(
            authoritative_tmux_session(Some("inflight-owner"), Some("token-fallback")),
            Some("inflight-owner".to_string())
        );
        assert_eq!(
            authoritative_tmux_session(None, Some("token-fallback")),
            Some("token-fallback".to_string())
        );
    }

    #[tokio::test]
    async fn provider_scoped_snapshot_timeout_does_not_fallback_to_provider_scan() {
        let registry = HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        registry
            .register(ProviderKind::Codex.as_str().to_string(), shared.clone())
            .await;

        let channel = ChannelId::new(42);
        let token = Arc::new(CancelToken::new());
        assert!(
            crate::services::discord::mailbox_try_start_turn(
                shared.as_ref(),
                channel,
                token,
                UserId::new(1),
                MessageId::new(2),
            )
            .await,
            "test mailbox turn should make fallback provider scan look engaged"
        );

        let _settings_guard = shared.settings.write().await;
        let snapshot = registry
            .snapshot_watcher_state_for_provider(&ProviderKind::Codex, channel.get())
            .await;

        assert!(
            snapshot.is_none(),
            "provider/channel resolve timeout must not scan a possibly wrong same-provider runtime"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn mailbox_snapshot_absent_channel_is_peek_only_for_health() {
        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().expect("temp runtime root");
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        let registry = HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        registry
            .register(ProviderKind::Codex.as_str().to_string(), shared.clone())
            .await;

        let channel = ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
        assert!(
            crate::services::discord::ChannelMailboxRegistry::global_handle(channel).is_none(),
            "test channel should start without a process-global mailbox"
        );

        let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel).await;
        assert!(snapshot.cancel_token.is_none());
        assert!(snapshot.active_user_message_id.is_none());
        assert!(snapshot.intervention_queue.is_empty());
        assert!(
            crate::services::discord::ChannelMailboxRegistry::global_handle(channel).is_none(),
            "snapshotting an absent mailbox must not create or globalize one"
        );

        let watcher = registry
            .snapshot_watcher_state_for_provider(&ProviderKind::Codex, channel.get())
            .await;
        assert!(
            watcher.is_none(),
            "health watcher-state for an absent mailbox/session should report absence"
        );
        assert!(
            crate::services::discord::ChannelMailboxRegistry::global_handle(channel).is_none(),
            "health observation must not materialize a mailbox"
        );

        let health = build_health_snapshot(&registry).await;
        assert!(
            health.mailboxes.is_empty(),
            "health snapshot should tolerate providers with no mailbox entries"
        );
        assert!(
            crate::services::discord::ChannelMailboxRegistry::global_handle(channel).is_none(),
            "health snapshot construction must remain peek-only for absent channels"
        );
    }

    #[test]
    fn health_detail_marks_same_episode_guarded_finish_occupancy_residual() {
        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().expect("temp runtime root");
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("health detail test runtime")
            .block_on(async {
                let registry = HealthRegistry::new();
                let shared = crate::services::discord::make_shared_data_for_tests();
                registry
                    .register(ProviderKind::Claude.as_str().to_string(), shared.clone())
                    .await;
                let channel =
                    ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
                let active_user_msg_id = 5_068_301;
                let token = Arc::new(CancelToken::new());
                let nonce = token.turn_nonce().expect("fresh token nonce").to_string();
                assert!(
                    crate::services::discord::mailbox_try_start_turn(
                        &shared,
                        channel,
                        token,
                        UserId::new(7),
                        MessageId::new(active_user_msg_id),
                    )
                    .await
                );
                shared.turn_finalizer.guarded_finish_residues().insert(
                    channel,
                    crate::services::discord::turn_finalizer::GuardedFinishResidue {
                        expected_user_msg_id: 5_068_300,
                        active_user_msg_id,
                        generation: 0,
                        provider: ProviderKind::Claude,
                        terminal_turn_nonce: Some(nonce.clone()),
                        active_turn_nonce: Some(nonce),
                        observed_before: std::time::Instant::now(),
                        allow_completion_cleanup: true,
                        terminal_was_cancel: false,
                    },
                );

                let json = serde_json::to_value(build_health_snapshot(&registry).await)
                    .expect("serialize residual mailbox health");
                assert_eq!(json["mailboxes"][0]["agent_turn_status"], "residual");
                assert_eq!(
                    json["mailboxes"][0]["active_user_message_id"],
                    active_user_msg_id
                );
            });
    }

    /// #5071 T4-B4 (4987 S4): the divergence observe call in
    /// `watcher_state_snapshot_for_shared` is severable without any of
    /// `reachability::divergence`'s own tests failing (they are pure/local),
    /// so this drives the real builder end to end — registry binding on a live
    /// file, in-flight row on a dead path — and asserts the record it emits.
    #[cfg(unix)]
    mod row_coordinate_divergence_wiring {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        use poise::serenity_prelude::ChannelId;

        use crate::services::provider::ProviderKind;

        #[derive(Clone)]
        struct CapturingWriter(Arc<std::sync::Mutex<Vec<u8>>>);

        impl std::io::Write for CapturingWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturingWriter {
            type Writer = CapturingWriter;

            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        /// Install a WARN-level capturing subscriber for the duration of `run`.
        /// `set_default` is thread-local and the record is emitted on the
        /// polling thread, so callers must stay on `flavor = "current_thread"`.
        async fn capture_warn<F, R>(run: F) -> (R, String)
        where
            F: std::future::Future<Output = R>,
        {
            let buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .with_ansi(false)
                .without_time()
                .with_writer(CapturingWriter(buffer.clone()))
                .finish();
            crate::logging::test_capture::pin_callsite_interest();
            let _guard = tracing::subscriber::set_default(subscriber);
            let result = run.await;
            let output = String::from_utf8_lossy(
                &buffer.lock().unwrap_or_else(|poison| poison.into_inner()),
            )
            .into_owned();
            (result, output)
        }

        fn watcher_handle(
            tmux_session_name: &str,
            output_path: &str,
        ) -> crate::services::discord::TmuxWatcherHandle {
            crate::services::discord::TmuxWatcherHandle {
                tmux_session_name: tmux_session_name.to_string(),
                output_path: output_path.to_string(),
                paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                resume_offset: Arc::new(std::sync::Mutex::new(None)),
                cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                pause_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                turn_delivered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                last_heartbeat_ts_ms: Arc::new(std::sync::atomic::AtomicI64::new(
                    crate::services::discord::tmux_watcher_now_ms(),
                )),
            }
        }

        #[test]
        fn reachability_operand_uses_the_canonical_ledger_path() {
            let tmp = tempfile::tempdir().expect("temp runtime root");
            let _env =
                crate::config::TestEnvVarGuard::set_path(super::AGENTDESK_ROOT_DIR_ENV, tmp.path());
            let provider = ProviderKind::Codex;
            let channel =
                ChannelId::new(super::NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            use crate::services::discord::health::reachability::ledger::ledger_path;
            let path = ledger_path(&provider, channel.get()).expect("canonical ledger path");
            std::fs::create_dir_all(path.parent().expect("ledger parent"))
                .expect("create canonical ledger directory");
            std::fs::write(&path, b"not-json").expect("write present ledger operand");

            assert!(
                super::super::reachability_ledger_operand_exists(&provider, channel.get()),
                "the snapshot presence probe must resolve the same path as ledger readers and writers"
            );
        }

        #[tokio::test(flavor = "current_thread")]
        async fn watcher_state_snapshot_abstains_when_reachability_ledger_is_absent() {
            let tmp = tempfile::tempdir().expect("temp runtime root");
            let _env =
                crate::config::TestEnvVarGuard::set_path(super::AGENTDESK_ROOT_DIR_ENV, tmp.path());

            let provider = ProviderKind::Codex;
            let channel =
                ChannelId::new(super::NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            let tmux_session_name = "AgentDesk-codex-adk-t5-s6a-missing-ledger";
            let shared = crate::services::discord::make_shared_data_for_tests();
            let output = tmp.path().join("t5-s6a-missing-ledger.jsonl");
            std::fs::write(&output, "{\"type\":\"assistant\"}\n")
                .expect("write transcript fixture");
            shared.tmux_watchers.insert(
                channel,
                watcher_handle(tmux_session_name, output.to_str().expect("utf8 path")),
            );

            assert!(
                !super::super::reachability_ledger_operand_exists(&provider, channel.get()),
                "fixture must start without a ledger"
            );

            let snapshot = super::super::watcher_state_snapshot_for_shared(
                provider.as_str(),
                shared,
                channel,
                0,
            )
            .await
            .expect("live watcher must produce a snapshot");
            assert!(
                snapshot.reachability_observation().is_none(),
                "missing ledger must remain an absent warrant operand"
            );
        }

        #[tokio::test(flavor = "current_thread")]
        async fn watcher_state_snapshot_records_row_vs_registry_identity_divergence() {
            let tmp = tempfile::tempdir().expect("temp runtime root");
            let _env =
                crate::config::TestEnvVarGuard::set_path(super::AGENTDESK_ROOT_DIR_ENV, tmp.path());

            let provider = ProviderKind::Codex;
            let channel =
                ChannelId::new(super::NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            let tmux_session_name = "AgentDesk-codex-adk-t4b4-wiring";
            let shared = crate::services::discord::make_shared_data_for_tests();

            // #4986 형상1 fixture: the registry tails a live native transcript
            // while the row still names a path that does not stat.
            let native = tmp.path().join("t4b4-registry-native.jsonl");
            std::fs::write(&native, "{\"type\":\"assistant\"}\n").expect("write registry fixture");
            shared.tmux_watchers.insert(
                channel,
                watcher_handle(tmux_session_name, native.to_str().expect("utf8 path")),
            );
            let missing_wrapper = tmp.path().join("t4b4-row-wrapper-missing.jsonl");
            let row = crate::services::discord::inflight::InflightTurnState::new(
                provider.clone(),
                channel.get(),
                None,
                5_071_000_000_004_000,
                5_071_000_000_004_001,
                5_071_000_000_004_002,
                "t4-b4 wiring fixture".to_string(),
                None,
                Some(tmux_session_name.to_string()),
                Some(missing_wrapper.to_str().expect("utf8 path").to_string()),
                None,
                0,
            );
            crate::services::discord::inflight::save_inflight_state(&row)
                .expect("persist row fixture");

            let (snapshot, logs) = capture_warn(super::super::watcher_state_snapshot_for_shared(
                provider.as_str(),
                shared,
                channel,
                0,
            ))
            .await;

            let snapshot = snapshot.expect("a channel with a live watcher and a row snapshots");
            assert_eq!(
                snapshot.inflight_output_path.as_deref(),
                missing_wrapper.to_str(),
                "the fixture row must be the one the builder observed"
            );
            let records: Vec<&str> = logs
                .lines()
                .filter(|line| line.contains("counter=\"reachability_row_coordinate_divergence\""))
                .collect();
            assert_eq!(
                records.len(),
                1,
                "one build must emit exactly one divergence record; got:\n{logs}"
            );
            assert!(
                records[0].contains("outcome=\"row_path_unresolvable_while_registry_live\""),
                "the record must carry the #4986 형상1 outcome; got:\n{}",
                records[0]
            );
        }
    }
}
