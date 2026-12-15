use super::*;
mod admitted;
use admitted::claim_tui_direct_synthetic_turn_prepared;

#[derive(Clone, Copy)]
pub(super) struct SyntheticClaimIdentity<'a> {
    pub(super) shared: &'a Arc<SharedData>,
    pub(super) provider: &'a ProviderKind,
    pub(super) channel_id: ChannelId,
    pub(super) tmux_session_name: &'a str,
    pub(super) prompt_text: &'a str,
    pub(super) anchor_message_id: MessageId,
    pub(super) lease: &'a ExternalInputRelayLease,
    pub(super) register_deferred_start: bool,
    pub(super) native_turn: Option<&'a str>,
    pub(super) transition:
        Option<&'a crate::services::discord::session_transition::SessionTransitionGuard>,
}

pub(super) struct SyntheticClaimPreparation<'a> {
    pub(super) identity: SyntheticClaimIdentity<'a>,
    pub(super) output_path: Option<PathBuf>,
    pub(super) start_offset: u64,
    pub(super) relay_owner: ExternalInputRelayOwner,
    pub(super) relay_owner_kind: RelayOwnerKind,
}

#[cfg(test)]
pub(in crate::services::discord::tui_prompt_relay) async fn claim_tui_direct_synthetic_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    tmux_session_name: &str,
    prompt_text: &str,
    anchor_message_id: MessageId,
    lease: &ExternalInputRelayLease,
) -> TuiDirectSyntheticTurnClaim {
    claim_tui_direct_synthetic_turn_inner::<false>(
        shared,
        provider,
        channel_id,
        tmux_session_name,
        (prompt_text, anchor_message_id),
        lease,
        (None, None),
    )
    .await
}

pub(in crate::services::discord::tui_prompt_relay) async fn claim_tui_direct_synthetic_turn_inner<
    const DEFERRED: bool,
>(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    tmux_session_name: &str,
    prompt: (&str, MessageId),
    lease: &ExternalInputRelayLease,
    source: (Option<&(String, u64)>, Option<&str>),
) -> TuiDirectSyntheticTurnClaim {
    let (prompt_text, anchor_message_id) = prompt;
    let (captured_source, native_turn) = source;
    if crate::services::tui_o::turn_mode::transcript_turns(channel_id.get()) {
        return TuiDirectSyntheticTurnClaim::new(lease.relay_owner, false);
    }
    let (binding, output_path, relay_owner) =
        synthetic_relay_source(shared, provider.as_str(), channel_id, tmux_session_name);
    let relay_owner_kind = match relay_owner {
        ExternalInputRelayOwner::TmuxWatcher => RelayOwnerKind::Watcher,
        ExternalInputRelayOwner::SessionBoundRelay => RelayOwnerKind::SessionBoundRelay,
        _ => return TuiDirectSyntheticTurnClaim::new(relay_owner, false),
    };
    let relay_last_offset = external_input_relay_start_offset(provider, binding.as_ref());
    // #3358 round 2: carry the committed frontier forward, but ONLY for the
    // CURRENT wrapper generation (stale → `None` → no content skip).
    // The `tmux` module is `#[cfg(unix)]`; on non-unix targets (windows CI
    // cross-compile check) there is no committed frontier to carry forward, so
    // `None` (no carry-forward) is the correct, behavior-preserving default.
    #[cfg(unix)]
    let committed_relay_offset =
        super::super::super::tmux::committed_frontier_for_current_generation(
            shared,
            channel_id,
            tmux_session_name,
        );
    #[cfg(not(unix))]
    let committed_relay_offset: Option<u64> = None;
    // A Codex input whose native turn the rollout already holds starts at that turn's record.
    let native_source = native_turn
        .filter(|_| provider == &ProviderKind::Codex)
        .zip(output_path.as_deref())
        .and_then(|(turn, path)| {
            match super::super::idle_transcript_scan::resolve_codex_turn_prompt_end(
                path,
                turn,
                prompt_text,
            ) {
                Ok(super::super::idle_transcript_scan::CodexTurnPrompt::Found(end)) => {
                    Some((path.to_str()?.to_string(), end))
                }
                _ => None,
            }
        });
    let captured_source = native_source.as_ref().or(captured_source);
    let start_offset = match captured_source {
        Some((path, offset)) => {
            if output_path.as_deref() != Some(Path::new(path))
                || std::fs::metadata(path).map_or(true, |metadata| *offset > metadata.len())
                || lease.turn_id.as_deref().is_none_or(str::is_empty)
            {
                return TuiDirectSyntheticTurnClaim::new(relay_owner, false);
            }
            *offset
        }
        None => synthetic_start_offset_carry_forward(relay_last_offset, committed_relay_offset),
    };
    if start_offset > relay_last_offset {
        tracing::info!(
            provider = %provider.as_str(),
            channel_id = channel_id.get(),
            tmux_session_name = %tmux_session_name,
            anchor_message_id = anchor_message_id.get(),
            relay_last_offset,
            committed_relay_offset = committed_relay_offset.unwrap_or(0),
            start_offset,
            "#3358 synthetic inflight offset-authority handover: carried committed relay frontier forward"
        );
    }
    // Heap-own the claim future before polling its nested database calls.
    let prepared = claim_tui_direct_synthetic_turn_prepared(SyntheticClaimPreparation {
        identity: SyntheticClaimIdentity {
            shared,
            provider,
            channel_id,
            tmux_session_name,
            prompt_text,
            anchor_message_id,
            lease,
            register_deferred_start: DEFERRED,
            native_turn,
            transition: None,
        },
        output_path,
        start_offset,
        relay_owner,
        relay_owner_kind,
    });
    Box::pin(prepared).await
}

pub(in crate::services::discord::tui_prompt_relay) fn synthetic_relay_has_consumer(
    shared: &Arc<SharedData>,
    provider: &str,
    channel_id: ChannelId,
    tmux_session_name: &str,
) -> bool {
    synthetic_relay_source(shared, provider, channel_id, tmux_session_name).2
        != ExternalInputRelayOwner::BridgeAdapter
}

fn synthetic_relay_source(
    shared: &Arc<SharedData>,
    provider: &str,
    channel_id: ChannelId,
    tmux_session_name: &str,
) -> (
    Option<crate::services::tui_prompt_dedupe::TuiRuntimeBinding>,
    Option<PathBuf>,
    ExternalInputRelayOwner,
) {
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(tmux_session_name);
    let binding = external_input_relay_binding(provider, tmux_session_name, channel_id, binding);
    let output_path = external_input_relay_output_path(
        shared,
        provider,
        tmux_session_name,
        channel_id,
        binding.as_ref(),
    );
    let live_producer_present =
        crate::services::cluster::relay_producer_registry::global_relay_producer_registry()
            .get_live_producer(tmux_session_name)
            .is_some();
    let relay_owner = tui_direct_synthetic_relay_owner(
        tui_direct_watcher_can_own_output(
            &shared.tmux_watchers,
            tmux_session_name,
            output_path.as_deref(),
        ),
        session_bound_discord_delivery_enabled(),
        live_producer_present,
        tui_direct_watcher_covers_output(
            &shared.tmux_watchers,
            tmux_session_name,
            output_path.as_deref(),
        ),
    );
    (binding, output_path, relay_owner)
}

/// Whether the live tmux watcher reads `output_path` itself, path aliases included. The
/// session-bound sink only hears what that watcher reads, so another file starves it.
pub(in crate::services::discord::tui_prompt_relay) fn tui_direct_watcher_covers_output(
    watchers: &super::super::super::TmuxWatcherRegistry,
    tmux_session_name: &str,
    output_path: Option<&Path>,
) -> bool {
    if watchers.tmux_session_live_for_relay(tmux_session_name) != Some(true) {
        return false;
    }
    // No output path, or the same uncanonicalizable string, counts as covered, as in
    // `tui_direct_watcher_can_own_output`.
    let Some(output_path) = output_path else {
        return true;
    };
    let canonical =
        |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    watchers
        .watcher_output_path(tmux_session_name)
        .is_some_and(|watcher_path| canonical(Path::new(&watcher_path)) == canonical(output_path))
}

impl TuiDirectSyntheticTurnClaim {
    pub(super) fn new(relay_owner: ExternalInputRelayOwner, claimed: bool) -> Self {
        Self {
            relay_owner,
            claimed,
        }
    }
}

impl SyntheticClaimIdentity<'_> {
    pub(super) fn register_episode(&self, active_turn_nonce: Option<&str>) {
        if self.register_deferred_start {
            // #3154: bind the admitted episode before either durable row write can
            // release the watcher gate. Adoption uses the existing actor nonce.
            self.shared.turn_finalizer.register_start(
                super::super::super::turn_finalizer::TurnKey::new(
                    self.channel_id,
                    self.anchor_message_id.get(),
                    self.shared.restart.current_generation,
                )
                .with_episode_nonce(active_turn_nonce),
                self.provider.clone(),
                RelayOwnerKind::Watcher,
                self.shared,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::services::discord) fn build_tui_direct_synthetic_inflight_state(
    provider: ProviderKind,
    channel_id: ChannelId,
    user_msg_id: MessageId,
    current_msg_id: Option<MessageId>,
    prompt_text: &str,
    tmux_session_name: &str,
    output_path: Option<&Path>,
    start_offset: u64,
    lease: &ExternalInputRelayLease,
    relay_owner_kind: RelayOwnerKind,
) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        provider,
        channel_id.get(),
        None,
        TUI_DIRECT_SYNTHETIC_OWNER_USER_ID,
        user_msg_id.get(),
        current_msg_id.map(MessageId::get).unwrap_or(0),
        prompt_text.to_string(),
        None,
        Some(tmux_session_name.to_string()),
        output_path.and_then(|path| path.to_str().map(str::to_string)),
        None,
        start_offset,
    );
    state.current_msg_len =
        super::super::super::formatting::build_processing_status_block("⠋").len();
    state.session_key = lease.session_key.clone();
    state.external_turn_id = lease.turn_id.clone();
    state.runtime_kind = lease.runtime_kind;
    state.turn_source = TurnSource::ExternalInput;
    state.set_relay_owner_kind(relay_owner_kind);
    // #3099 codex re-review (P2): pin THIS turn's injected `⏳` message id onto
    // the inflight so the `user_msg_id == 0` completion cleanup can target this
    // turn's own message instead of whatever later injection has since
    // overwritten the single shared prompt-anchor slot.
    state.injected_prompt_message_id = Some(user_msg_id.get());
    state
}

/// Test seam: the production TUI-direct synthetic claim, for the watcher's
/// terminal-commit tests outside this module.
#[cfg(all(test, unix))]
pub(in crate::services::discord) async fn claim_tui_direct_synthetic_turn_for_tests(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    tmux_session_name: &str,
    prompt_text: &str,
    anchor_message_id: MessageId,
    lease: &ExternalInputRelayLease,
) -> bool {
    claim_tui_direct_synthetic_turn(
        shared,
        provider,
        channel_id,
        tmux_session_name,
        prompt_text,
        anchor_message_id,
        lease,
    )
    .await
    .claimed
}
