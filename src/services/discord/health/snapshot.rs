use poise::serenity_prelude::ChannelId;
use serde::Serialize;
use serde_json::{Value, json};

use super::e2e_cells::E2eCells;

mod provider_status;

// #5942 r4: the relay-verdict operand assembly lives in a child module so this
// file — a registered `shrink` giant (#5447) — does not grow to carry it. The
// gate here replaces the per-item `#[cfg(unix)]` the four moved items carried.
#[cfg(unix)]
mod relay_probe;
// The per-channel assembly lives in a child so this registered giant does not grow.
pub(super) mod health_observation;

use super::liveness_authority::CaptureCoordinateObservation;
use super::mailbox::{MailboxHealthSnapshot, PersistedQueues};
use super::provider_probe::{self, ProviderHealthSnapshot};
#[cfg(unix)]
use super::reachability::composite::{
    RelayVerdictProbe, observe_relay_verdict, reachability_ledger_operand_exists,
    relay_verdict_source,
};
#[cfg(unix)]
use super::reachability::verdict::ReachabilityVerdict;
use super::redaction;
use super::session_enrichment::SessionEnrichment;
use super::transcript_binding_stall::{self, resolve_bound_selector};
use super::unpaired_active_token::{self, RelayHealthBuildInput, build_relay_health_snapshot};
use super::{BotTokenReloadScopes, HealthRegistry, bot_token_reload_scopes};
use crate::services::discord::relay_health::{
    DurableFrontierObservation, RelayActiveTurn, RelayHealthSnapshot, RelayStallState,
};
use crate::services::discord::{self, SharedData};
use crate::services::provider::ProviderKind;
#[cfg(unix)]
use relay_probe::{RelayPolaritySinks, detail_executor_witness, relay_verdict_probe_operands};

mod status;
pub use status::HealthStatus;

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

pub(super) fn cell_filter() -> impl Fn(u64) -> bool {
    let cells = std::cell::LazyCell::new(E2eCells::new);
    move |id| id != 0 && cells.contains(ChannelId::new(id))
}

pub(super) fn append_cell_alarms(body: &mut Value, alarms: impl Iterator<Item = Value>) {
    let cells = &mut body["e2e_cells"];
    if cells.is_null() {
        *cells = json!(E2eCells::default());
    }
    match &mut cells["alarms"] {
        Value::Array(existing) => existing.extend(alarms),
        slot => *slot = Value::Array(alarms.collect()),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct DiscordHealthSnapshot {
    status: HealthStatus,
    fully_recovered: bool,
    #[serde(skip)]
    without_registry: Option<(HealthStatus, bool)>,
    version: &'static str,
    uptime_secs: u64,
    global_active: usize,
    global_finalizing: usize,
    deferred_hooks: usize,
    queue_depth: usize,
    watcher_count: usize,
    recovery_duration: f64,
    #[cfg_attr(test, ts(skip))]
    bot_token_reload_scopes: BotTokenReloadScopes,
    degraded_reasons: Vec<String>,
    #[serde(skip_serializing_if = "super::e2e_cells::E2eCells::is_empty")]
    #[cfg_attr(test, ts(skip))]
    e2e_cells: super::e2e_cells::E2eCells,
    /// #5942: channels whose reachability ledger outlived every producer that
    /// could resolve it, and which therefore withdrew from the health polarity
    /// instead of pinning the node non-GREEN forever. Beside `degraded_reasons`,
    /// never inside it, and re-projected onto the public `/api/health` body by
    /// `routes::health_api::public_health_json`. How to read it — count the
    /// entries, never test emptiness — is in `relay_probe`'s module doc.
    expired_relay_ledgers: Vec<String>,
    /// Quiescent channels whose relay verdict is still never observed.
    idle_unobserved_relays: Vec<String>,
    /// Providers whose latest restart-marking pass left rows unmarked; beside `degraded_reasons`,
    /// never inside it, because marking runs during every deploy.
    #[cfg_attr(test, ts(skip))]
    restart_marking_short_passes: Vec<discord::inflight::ShortPass>,
    providers: Vec<ProviderHealthSnapshot>,
    #[cfg_attr(test, ts(skip))]
    mailboxes: Vec<MailboxHealthSnapshot>,
    /// Mailbox reads that did not answer by the deadline; their channels are not in `mailboxes`
    /// as idle.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(skip))]
    mailbox_observation_failures: Vec<health_observation::MailboxReadFailure>,
    #[serde(skip_serializing_if = "PersistedQueues::is_empty")]
    #[cfg_attr(test, ts(skip))]
    persisted_queues: PersistedQueues,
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
        let providers = self.provider_entries_snapshot().await;
        for entry in &providers {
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
        super::e2e_cells::E2eCells::is_configured_cell,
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

/// Build the detailed health check snapshot for authenticated/local diagnostics.
pub async fn build_health_snapshot(registry: &HealthRegistry) -> DiscordHealthSnapshot {
    build_health_snapshot_inner(registry, true).await
}

/// Build the public health check snapshot without the detail-only payload.
pub async fn build_public_health_snapshot(registry: &HealthRegistry) -> DiscordHealthSnapshot {
    build_health_snapshot_inner(registry, false).await
}

async fn build_health_snapshot_inner(
    registry: &HealthRegistry,
    include_mailbox_details: bool,
) -> DiscordHealthSnapshot {
    let deadline = health_observation::snapshot_deadline();
    let uptime_secs = registry.started_at.elapsed().as_secs();
    let version = env!("CARGO_PKG_VERSION");

    let providers = registry.provider_entries_snapshot().await;
    let mut provider_entries = Vec::new();
    let mut degraded_reasons = Vec::new();
    let mut e2e_cells = super::e2e_cells::E2eCells::new();
    // #5942: expired reachability ledgers are published here instead of in
    // `degraded_reasons`. Separate vector, not a bool or a count: the entry
    // names the channel whose ledger outlived its producer, which is what an
    // operator needs to see the set growing.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let (mut expired_relay_ledgers, mut idle_unobserved_relays) = (Vec::new(), Vec::new());
    let mut status = HealthStatus::Healthy;
    let mut fully_recovered = true;
    let mut deferred_hooks = 0usize;
    let mut queue_depth = 0usize;
    let mut watcher_count = 0usize;
    let mut recovery_duration = 0.0f64;
    let mut mailbox_entries = Vec::new();
    let mut read_failures = Vec::new();
    let mut persisted_queues = PersistedQueues::new();
    let mut provider_active_turns = 0usize;
    // Read the authority switch once per snapshot. Structural polarity is a
    // no-op, so the public build skips channel observation entirely (#5736).
    #[cfg(unix)]
    let composite_governs_polarity = relay_verdict_source().governs_health_polarity();
    #[cfg(unix)]
    let observe_channels = include_mailbox_details || composite_governs_polarity;
    #[cfg(not(unix))]
    let observe_channels = include_mailbox_details;

    let first_reads = health_observation::first_reads(&providers, deadline).await;
    for (entry, observations) in providers.iter().zip(&first_reads) {
        let provider_probe = provider_probe::probe_provider(entry, observations, &mut e2e_cells);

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
                #[cfg(unix)]
                registry,
                entry,
                provider_kind: &provider_kind,
                include_mailbox_details,
                #[cfg(unix)]
                composite_governs_polarity,
                deadline,
            },
            observed_mailboxes,
            health_observation::Sinks {
                #[cfg(unix)]
                e2e_cells: &mut e2e_cells,
                #[cfg(unix)]
                relay_polarity: RelayPolaritySinks {
                    degraded_reasons: &mut degraded_reasons,
                    expired_relay_ledgers: &mut expired_relay_ledgers,
                    idle_unobserved_relays: &mut idle_unobserved_relays,
                    status: &mut status,
                },
                mailbox_entries: &mut mailbox_entries,
                read_failures: &mut read_failures,
                persisted_queues: &mut persisted_queues,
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
    e2e_cells.collect_alarms(
        transcript_binding_stall::health_reasons(),
        &mut status,
        &mut degraded_reasons,
    );
    for reason in super::channel_home_seed::health_reasons(registry).await {
        status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.push(reason);
    }

    DiscordHealthSnapshot {
        status,
        fully_recovered,
        without_registry: None,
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
        e2e_cells,
        expired_relay_ledgers,
        idle_unobserved_relays,
        restart_marking_short_passes: discord::inflight::short_passes(),
        providers: provider_entries,
        mailboxes: mailbox_entries,
        mailbox_observation_failures: read_failures,
        persisted_queues,
    }
    .require_providers()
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
    use super::HealthStatus;
    #[cfg(unix)]
    use crate::config::RelayVerdictSource;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    #[cfg(unix)]
    use crate::services::discord::health::reachability::composite::{
        RelayVerdict, apply_relay_verdict_polarity,
    };
    #[cfg(unix)]
    use crate::services::discord::health::reachability::composite::{
        compose_relay_verdict, set_relay_verdict_source_for_tests,
    };
    #[cfg(unix)]
    use crate::services::discord::health::reachability::verdict::{
        ReachabilityUnknownReason, ReachabilityVerdict,
    };
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::discord::relay_health::RelayActiveTurn;
    use crate::services::provider::{CancelToken, ProviderKind};
    use chrono::TimeZone;

    const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";
    static NEXT_ABSENT_MAILBOX_CHANNEL: AtomicU64 = AtomicU64::new(9_406_800_000_000);

    struct EnvGuard;

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
        }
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
            // An active turn gives the channel a vote even before it has a ledger.
            let channel = ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            crate::services::discord::host_teardown_gate::test_support::nameless_turn(&shared, channel).await;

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

    #[cfg(unix)]
    async fn retire_mirror(
        root: &std::path::Path,
        shared: Arc<crate::services::discord::SharedData>,
        provider: ProviderKind,
        channel: ChannelId,
        name: String,
    ) -> String {
        use crate::services::discord::host_defer_gate::TmuxMirrorEpoch;
        use crate::services::discord::turn_presence::activity::tests::BindingRoot;
        use crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session;

        let root = root.to_owned();
        tokio::task::spawn_blocking(move || {
            let _bindings = BindingRoot::enter(&root);
            let binding = runtime_binding_for_tmux_session(&name).unwrap();
            crate::logging::tests::capture_logs_with_default_filter(|| {
                let _ = TmuxMirrorEpoch::capture(&name)
                    .unwrap()
                    .evict_confirmed_orphan(
                        &shared,
                        &provider,
                        &name,
                        Some(&binding),
                        (Some(channel.get()), channel.get()),
                        Some(channel),
                    );
            })
        })
        .await
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn retired_relay_abstains_only_without_input_delivery_or_finalizer_work() {
        use crate::services::discord::host_defer_gate::TmuxMirrorEpoch;
        use crate::services::discord::inflight::RelayOwnerKind;
        use crate::services::discord::outbound::delivery_record::{
            DeliveryRecord, DurableLease, delivery_record_path,
        };
        use crate::services::discord::turn_finalizer::TurnKey;
        use crate::services::discord::turn_presence::activity::tests::{
            BindingRoot, log_turn_source,
        };
        use crate::services::session_host::record_tmux_host_marker;
        use crate::services::tmux_common::spawn_markers::{
            stamp_session_generation_marker, write_spawn_nonce,
        };
        use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding};
        use crate::services::turn_orchestrator::pending_queue_file_path;

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let binding_root = BindingRoot::enter(root.path());
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let registry = HealthRegistry::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            let provider = ProviderKind::Claude;
            registry
                .register(provider.as_str().to_owned(), shared.clone())
                .await;
            let channel =
                ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            shared.mailboxes.handle(channel);
            let name = format!("archived-relay-{channel}");
            record_tmux_host_marker(&name);
            assert!(
                shared
                    .tmux_watchers
                    .restore_owner_channel_for_tmux_session(&name, channel)
            );
            let seed = |provider: &ProviderKind, channel: ChannelId, name: &str, body: &[u8]| {
                stamp_session_generation_marker(name).unwrap();
                let nonce = write_spawn_nonce(name).unwrap();
                let transcript = root
                    .path()
                    .join("provider-home")
                    .join(format!("{name}.jsonl"));
                std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
                std::fs::write(&transcript, body).unwrap();
                log_turn_source(provider, channel.get(), name, &nonce, &transcript);
                transcript
            };
            for native in [ProviderKind::Claude, ProviderKind::Codex] {
                let native_shared = crate::services::discord::make_shared_data_for_tests();
                let native_registry = HealthRegistry::new();
                native_registry
                    .register(native.as_str().to_owned(), native_shared.clone())
                    .await;
                let native_channel =
                    ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
                let native_name = format!("archived-native-{native_channel}");
                native_shared.mailboxes.handle(native_channel);
                record_tmux_host_marker(&native_name);
                let owed = br#"{"type":"assistant","text":"unposted"}"#;
                let transcript = seed(&native, native_channel, &native_name, owed);
                assert!(
                    native_shared
                        .tmux_watchers
                        .restore_owner_channel_for_tmux_session(&native_name, native_channel)
                );
                assert!(dedupe::runtime_binding_for_tmux_session(&native_name).is_none());
                TmuxMirrorEpoch::capture(&native_name)
                    .unwrap()
                    .evict_confirmed_orphan(
                        &native_shared,
                        &native,
                        &native_name,
                        None,
                        (None, native_channel.get()),
                        Some(native_channel),
                    )
                    .unwrap();
                assert_eq!(
                    native_shared
                        .tmux_watchers
                        .owner_channel_for_tmux_session(&native_name),
                    Some(native_channel)
                );
                let snapshot = build_public_health_snapshot(&native_registry).await;
                let alarm = format!("relay_verdict_unknown_{}_{native_channel}", native.as_str());
                assert!(snapshot.degraded_reasons.contains(&alarm));
                assert!(!snapshot.idle_unobserved_relays.contains(&alarm));
                assert_eq!(std::fs::read(transcript).unwrap(), owed);
            }
            let transcript = seed(&provider, channel, &name, b"");
            let binding = TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: transcript.to_string_lossy().into_owned(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some("parent".into()),
                last_offset: 0,
                relay_last_offset: None,
            };
            check_relay(&registry, channel, "claude", true).await;
            dedupe::register_tmux_runtime_binding(&name, binding);
            dedupe::register_tmux_channel(&name, channel.get());
            retire_mirror(
                root.path(),
                shared.clone(),
                provider.clone(),
                channel,
                name.clone(),
            )
            .await;
            assert!(
                shared
                    .tmux_watchers
                    .owner_channel_for_tmux_session(&name)
                    .is_none()
            );
            check_relay(&registry, channel, "claude", false).await;

            let queue = pending_queue_file_path(&provider, &shared.token_hash, channel).unwrap();
            std::fs::create_dir_all(queue.parent().unwrap()).unwrap();
            std::fs::write(
                &queue,
                r#"[{"author_id":7,"message_id":12,"text":"waiting input"}]"#,
            )
            .unwrap();
            check_relay(&registry, channel, "claude", true).await;
            std::fs::write(&queue, "{incomplete").unwrap();
            check_relay(&registry, channel, "claude", true).await;
            std::fs::remove_file(&queue).unwrap();

            let delivery = delivery_record_path(&provider, channel.get()).unwrap();
            std::fs::create_dir_all(delivery.parent().unwrap()).unwrap();
            let claimed = DeliveryRecord {
                delivery_lease: Some(DurableLease {
                    holder_id: 1,
                    attempt_id: 1,
                    range: (0, 8),
                    deadline_epoch_ms: 100,
                    holder_generation: 1,
                }),
                ..DeliveryRecord::default()
            };
            std::fs::write(&delivery, serde_json::to_vec(&claimed).unwrap()).unwrap();
            check_relay(&registry, channel, "claude", true).await;
            std::fs::remove_file(&delivery).unwrap();

            shared.turn_finalizer.register_start(
                TurnKey::new(channel, 12, 1),
                provider,
                RelayOwnerKind::Watcher,
                &shared,
            );
            check_relay(&registry, channel, "claude", true).await;
        });
        drop(binding_root);
    }

    #[cfg(unix)]
    async fn check_relay(
        registry: &HealthRegistry,
        channel: ChannelId,
        provider: &str,
        degraded: bool,
    ) {
        let reason = format!("relay_verdict_unknown_{provider}_{channel}");
        for snapshot in [
            build_public_health_snapshot(registry).await,
            build_health_snapshot(registry).await,
        ] {
            assert_eq!(
                snapshot.degraded_reasons.contains(&reason),
                degraded,
                "{snapshot:?}"
            );
            assert_eq!(
                snapshot.idle_unobserved_relays.contains(&reason),
                !degraded,
                "{snapshot:?}"
            );
        }
    }

    #[cfg(unix)]
    const CODEX_ROLLOUT: &str = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}
{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"done"}}
{"type":"event_msg","payload":{"type":"token_count"}}
{"type":"event_msg","payload":{"type":"thread_settings_applied"}}
"#;

    #[cfg(unix)]
    const CLAUDE_TURN: &str = r#"{"type":"assistant","timestamp":"2026-08-17T01:02:03Z","message":{"model":"m","content":[{"type":"text","text":"done"}]}}
{"type":"result","session_id":"historical-session"}
"#;

    #[cfg(unix)]
    fn write_old(path: &std::path::Path, body: &str) {
        use std::time::{Duration, SystemTime};
        std::fs::write(path, body).unwrap();
        std::fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(300))
            .unwrap();
    }

    #[cfg(unix)]
    fn observe_old_relay(
        provider: &ProviderKind,
        channel: ChannelId,
        name: &str,
        transcript: &std::path::Path,
        body: &str,
    ) -> i64 {
        use crate::services::discord::health::reachability::{
            ledger::ledger_path,
            observation::{
                ReachabilityObservationState, capture_watcher_incarnation, observe_channel_at,
            },
        };
        use crate::services::tmux_common::spawn_markers::{
            stamp_session_generation_marker, write_spawn_nonce,
        };

        let generation = stamp_session_generation_marker(name).unwrap();
        let nonce = write_spawn_nonce(name).unwrap();
        let ledger = ledger_path(provider, channel.get()).unwrap();
        let observe = || {
            let snapshot =
                capture_watcher_incarnation(transcript, name, generation, Some(nonce.clone()))
                    .unwrap();
            let now = chrono::Utc::now().timestamp_millis() as u64;
            observe_channel_at(&ledger, snapshot.clone(), now, || Some(snapshot))
        };
        std::fs::write(transcript, b"").unwrap();
        assert_eq!(observe(), ReachabilityObservationState::Bootstrapped);
        write_old(transcript, body);
        assert!(matches!(
            observe(),
            ReachabilityObservationState::Recorded {
                unknown_reason: None,
                ..
            }
        ));
        generation
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn observed_old_relay_with_no_ranges_owed_abstains_but_not_a_rotated_source() {
        use crate::services::discord::TmuxWatcherHandle;

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let completed = "{\"type\":\"turn.completed\"}\n";
        let claude = "{\"type\":\"result\",\"session_id\":\"historical-session\"}\n";
        for (provider, turn, next, idle) in [
            (ProviderKind::Claude, claude, "", true),
            (ProviderKind::Claude, CLAUDE_TURN, "", false),
            (ProviderKind::Codex, completed, "", true),
            (ProviderKind::Codex, CODEX_ROLLOUT, "", true),
            (
                ProviderKind::Codex,
                completed,
                r#"{"type":"item.completed","item":{"type":"agent_message","text":"still working"}}"#,
                false,
            ),
            (
                ProviderKind::Codex,
                CODEX_ROLLOUT,
                r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
                false,
            ),
            (
                ProviderKind::Codex,
                CODEX_ROLLOUT,
                r#"{"type":"response_item","payload":{"type":"message","role":"user"}}"#,
                false,
            ),
            (
                ProviderKind::Codex,
                CODEX_ROLLOUT,
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant"}}"#,
                false,
            ),
        ] {
            let registry = HealthRegistry::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            registry
                .register(provider.as_str().to_owned(), shared.clone())
                .await;
            let channel =
                ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            shared.mailboxes.handle(channel);
            let name = format!("historical-relay-{channel}");
            let transcript = root.path().join(format!("{name}.jsonl"));
            let mut body = format!("{turn}{next}");
            if !next.is_empty() {
                body.push('\n');
            }
            observe_old_relay(&provider, channel, &name, &transcript, &body);
            shared.tmux_watchers.insert(
                channel,
                TmuxWatcherHandle {
                    tmux_session_name: name,
                    output_path: transcript.to_string_lossy().into_owned(),
                    paused: Arc::new(false.into()),
                    resume_offset: Arc::new(std::sync::Mutex::new(None)),
                    cancel: Arc::new(false.into()),
                    pause_epoch: Arc::new(0.into()),
                    turn_delivered: Arc::new(true.into()),
                    last_heartbeat_ts_ms: Arc::new(0.into()),
                },
            );
            check_relay(&registry, channel, provider.as_str(), !idle).await;
            if idle {
                let replacement = root.path().join("replacement.jsonl");
                write_old(&replacement, &body);
                std::fs::rename(&replacement, &transcript).unwrap();
                check_relay(&registry, channel, provider.as_str(), true).await;
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn retired_output_needs_full_delivery_and_the_same_completed_source_to_abstain() {
        use crate::services::discord::outbound::delivery_record::{
            self, DeliveredCommit, ExactJsonlSourceIdentity,
        };
        use crate::services::discord::turn_presence::activity::tests::BindingRoot;
        use crate::services::session_host::record_tmux_host_marker;
        use crate::services::tmux_common::spawn_markers::{
            stamp_session_generation_marker, write_spawn_nonce,
        };
        use crate::services::tui_o::shadow::binding_reader::source_id_for;
        use crate::services::tui_prompt_dedupe::binding_events::{
            BindingCause, CauseSource, Proposal, record_pending, record_verified,
        };
        use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding};

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _bindings = BindingRoot::enter(root.path());
        let _source_guard = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        for case in [
            "gap",
            "stale-frontier",
            "other-session",
            "wrong-generation",
            "rotated",
            "corrupt",
            "delivered",
            "source-switch",
            "unresolved",
            "reused",
            "reverified",
            "after-observation",
            "codex",
        ] {
            let (provider, runtime_kind, body) = if case == "codex" {
                (
                    ProviderKind::Codex,
                    RuntimeHandoffKind::CodexTui,
                    CODEX_ROLLOUT,
                )
            } else {
                (
                    ProviderKind::Claude,
                    RuntimeHandoffKind::ClaudeTui,
                    CLAUDE_TURN,
                )
            };
            let registry = HealthRegistry::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            registry
                .register(provider.as_str().to_owned(), shared.clone())
                .await;
            let channel =
                ChannelId::new(NEXT_ABSENT_MAILBOX_CHANNEL.fetch_add(1, Ordering::Relaxed));
            shared.mailboxes.handle(channel);
            let name = format!("retired-{case}-{channel}");
            let transcript = root.path().join(format!("{name}.jsonl"));
            record_tmux_host_marker(&name);
            let binding = |path: &std::path::Path, session: &str, end| TuiRuntimeBinding {
                runtime_kind,
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(session.into()),
                last_offset: end,
                relay_last_offset: None,
            };
            let receipt = |generation, end| ExactJsonlSourceIdentity {
                provider: provider.as_str().into(),
                tmux_session_name: name.clone(),
                turn_nonce: format!("delivered-{generation}"),
                range: (u64::from(case == "gap"), end),
                generation_mtime_ns: generation,
                offset_authority_channel_id: channel.get(),
                delivery_channel_id: channel.get(),
            };
            let restore = || {
                assert!(
                    shared
                        .tmux_watchers
                        .restore_owner_channel_for_tmux_session(&name, channel)
                );
            };
            let first = root.path().join(format!("{name}-first.jsonl"));
            let first_turn = body.replace("historical-session", "first-session");
            let first_end = first_turn.len() as u64;
            if case == "reused" {
                let generation = observe_old_relay(&provider, channel, &name, &first, &first_turn);
                dedupe::register_tmux_channel(&name, channel.get());
                dedupe::register_tmux_runtime_binding(
                    &name,
                    binding(&first, "first-session", first_end),
                );
                restore();
                delivery_record::record_historical_pinned_delivery(
                    &receipt(generation, first_end),
                    26,
                )
                .unwrap();
                let logs = retire_mirror(
                    root.path(),
                    shared.clone(),
                    provider.clone(),
                    channel,
                    name.clone(),
                )
                .await;
                assert!(!logs.contains("WARN"), "{logs}");
                check_relay(&registry, channel, provider.as_str(), false).await;
            }
            let observed = if case == "after-observation" {
                body.split_inclusive('\n').next().unwrap()
            } else {
                body
            };
            let generation = observe_old_relay(&provider, channel, &name, &transcript, observed);
            if observed != body {
                write_old(&transcript, body);
            }
            dedupe::register_tmux_channel(&name, channel.get());
            let end = body.len() as u64;
            let current = binding(&transcript, "historical-session", end);
            if case == "source-switch" {
                write_old(&first, &first_turn);
                dedupe::register_tmux_runtime_binding(
                    &name,
                    binding(&first, "first-session", first_end),
                );
            }
            if matches!(case, "reverified" | "unresolved") {
                let mut proposal = Proposal::for_binding_for_test(
                    Some(channel.get()),
                    &name,
                    &current,
                    None,
                    CauseSource::Launch,
                )
                .unwrap();
                if case == "unresolved" {
                    proposal.session_id = Some("other");
                    proposal.path = "other.jsonl";
                }
                record_pending(&proposal).unwrap();
                if case == "reverified" {
                    let source = source_id_for("historical-session", &transcript).unwrap();
                    record_verified(&proposal, &source).unwrap();
                    proposal.cause = CauseSource::Hook(BindingCause::SameSessionVerified);
                    record_verified(&proposal, &source).unwrap();
                }
            }
            dedupe::register_tmux_runtime_binding(&name, current);
            restore();
            if case == "stale-frontier" {
                delivery_record::write_delivered_frontier(
                    &provider,
                    channel.get(),
                    &name,
                    DeliveredCommit {
                        range: (0, end + 1),
                        generation_mtime_ns: generation,
                        attempts: 1,
                        panel_msg_id: Some(27),
                        panel_channel_id: Some(channel.get()),
                    },
                )
                .unwrap();
            } else {
                let mut receipt = receipt(generation, end);
                if case == "other-session" {
                    receipt.tmux_session_name = format!("{name}-other");
                    delivery_record::record_current_pinned_delivery(&receipt, 27).unwrap();
                } else {
                    delivery_record::record_historical_pinned_delivery(&receipt, 27).unwrap();
                }
            }
            match case {
                "wrong-generation" => {
                    stamp_session_generation_marker(&name).unwrap();
                }
                "rotated" => {
                    let replacement = root.path().join("replacement.jsonl");
                    write_old(&replacement, body);
                    std::fs::rename(replacement, &transcript).unwrap();
                }
                "corrupt" => {
                    let path =
                        delivery_record::delivery_record_path(&provider, channel.get()).unwrap();
                    std::fs::write(path, "{").unwrap();
                }
                _ => {}
            }
            let logs = retire_mirror(
                root.path(),
                shared.clone(),
                provider.clone(),
                channel,
                name.clone(),
            )
            .await;
            let settled = matches!(
                case,
                "delivered" | "reused" | "reverified" | "after-observation" | "codex"
            );
            let owner = shared.tmux_watchers.owner_channel_for_tmux_session(&name);
            let public = build_public_health_snapshot(&registry).await;
            let detail = build_health_snapshot(&registry).await;
            let alarm = format!("relay_verdict_unknown_{}_{channel}", provider.as_str());
            let outcome = |snapshot: &super::DiscordHealthSnapshot| {
                (
                    snapshot.degraded_reasons.contains(&alarm),
                    snapshot.idle_unobserved_relays.contains(&alarm),
                )
            };
            let expected = (!settled, settled);
            let restarted = HealthRegistry::new();
            let fresh = crate::services::discord::make_shared_data_for_tests();
            fresh.mailboxes.handle(channel);
            restarted
                .register(provider.as_str().to_owned(), fresh)
                .await;
            let after_restart = build_public_health_snapshot(&restarted).await;
            assert_eq!(
                (
                    owner,
                    outcome(&public),
                    outcome(&detail),
                    outcome(&after_restart)
                ),
                ((!settled).then_some(channel), expected, expected, expected),
                "{case}: {logs}"
            );
            if settled {
                assert!(!logs.contains("WARN"), "{logs}");
                let report = &detail
                    .mailboxes
                    .iter()
                    .find(|m| m.channel_id == channel.get())
                    .unwrap()
                    .reachability;
                assert_eq!(report.reason, Some("transcript_unresolved"));
                assert!(report.health_polarity_abstained);
                if case == "after-observation" {
                    let archived = transcript.with_extension("archived");
                    std::fs::rename(&transcript, &archived).unwrap();
                    std::os::unix::fs::symlink(archived, &transcript).unwrap();
                } else {
                    write_spawn_nonce(&name).unwrap();
                }
                check_relay(&registry, channel, provider.as_str(), true).await;
            }
        }
    }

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
                use crate::services::discord::host_teardown_gate::test_support::nameless_turn;

                nameless_turn(&shared, ChannelId::new(owned)).await;
                nameless_turn(&shared, ChannelId::new(released)).await;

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

    /// An `Unknown{TranscriptUnresolved}`: 4987 §4.1's "an unobservable relay
    /// is not a healthy one", and the plainest verdict that does not permit health.
    #[cfg(unix)]
    fn not_green() -> RelayVerdict {
        let composed = compose_relay_verdict(ReachabilityVerdict::unknown(
            ReachabilityUnknownReason::TranscriptUnresolved,
            0,
        ));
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
            &verdict,
            POLARITY_PROVIDER,
            POLARITY_CHANNEL,
            &mut composite_reasons,
            &mut Vec::new(),
            &mut composite_status,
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
            &verdict,
            POLARITY_PROVIDER,
            POLARITY_CHANNEL,
            &mut shadow_reasons,
            &mut Vec::new(),
            &mut shadow_status,
        );
        assert!(
            shadow_reasons.is_empty(),
            "Structural is a shadow: the same verdict must move no reason, got {shadow_reasons:?}"
        );
        assert_eq!(shadow_status, HealthStatus::Healthy);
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
}
