//! Explicit operator release of one mailbox episode. The mailbox lease is the
//! authority and the durable inflight row is only its projection (#5951 §2), so
//! a missing row neither hides the episode from inspect nor blocks release.
//!
//! Authority pins have TWO sources and both are refused. `restart_mode` lives
//! on the live `CancelToken` and is only PROJECTED onto the row (by
//! `sync_inflight_restart_mode_from_cancel`), so the token is checked first and
//! a planned-restart episode stays protected even with no row at all.
//! `rebind_origin` exists on the row alone: a release that finds no row cannot
//! observe it, and reports `rebind_pin_verified: false` rather than implying a
//! complete pin check.
use std::{
    sync::{Arc, OnceLock},
    time::Instant,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serenity::model::id::{ChannelId, MessageId};

use crate::services::discord::turn_finalizer::{
    FinalizeContext, FinalizeOutcome, TerminalEvent, TurnKey,
};
use crate::services::discord::{SharedData, inflight};
use crate::services::{
    provider::{CancelToken, ProviderKind},
    turn_orchestrator::{ChannelMailboxHandle, FinishTurnResult},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseIdentity {
    pub provider: String,
    pub channel_id: u64,
    pub generation: u64,
    pub runtime: String,
    pub user_message_id: u64,
    pub turn_nonce: String,
    pub started_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseRequest {
    pub expected: LeaseIdentity,
    pub reason: String,
}

#[derive(Debug, thiserror::Error)]
pub enum LeaseError {
    #[error("{0}")]
    Conflict(String),
    #[error("unobservable: {0}")]
    Unobservable(&'static str),
}

impl From<String> for LeaseError {
    fn from(message: String) -> Self {
        Self::Conflict(message)
    }
}

impl From<&str> for LeaseError {
    fn from(message: &str) -> Self {
        Self::Conflict(message.into())
    }
}

#[derive(Clone)]
pub struct OperatorRelease {
    pub request: ReleaseRequest,
    pub mailbox: Option<ChannelMailboxHandle>,
    pub observed_before: Instant,
    pub hold_bound_receipt: Option<(std::path::PathBuf, uuid::Uuid)>,
    pub clear_outcome: Arc<OnceLock<inflight::GuardedClearOutcome>>,
    pub native_stall: Option<Arc<CancelToken>>,
}

impl std::fmt::Debug for OperatorRelease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperatorRelease")
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

struct ActiveLease {
    identity: LeaseIdentity,
    token: Arc<CancelToken>,
    mailbox: ChannelMailboxHandle,
}

fn is_current_actor(
    shared: &SharedData,
    channel: ChannelId,
    mailbox: &ChannelMailboxHandle,
) -> bool {
    shared
        .mailbox_peek(channel)
        .is_some_and(|current| mailbox.same_actor(&current))
}

async fn active_lease(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    expected_actor: Option<&ChannelMailboxHandle>,
) -> Result<Option<ActiveLease>, LeaseError> {
    let mailbox = match expected_actor {
        Some(mailbox) if is_current_actor(shared, channel, mailbox) => mailbox.clone(),
        Some(_) => return Err("mailbox incarnation changed".into()),
        None => shared
            .mailbox_peek(channel)
            .ok_or(LeaseError::Unobservable("mailbox is not registered"))?,
    };
    let snapshot = mailbox.try_snapshot().await.map_err(|_| {
        LeaseError::Unobservable(if expected_actor.is_some() {
            "mailbox observation unavailable"
        } else {
            "mailbox actor did not answer"
        })
    })?;
    if expected_actor.is_some() && !is_current_actor(shared, channel, &mailbox) {
        return Err("mailbox incarnation changed".into());
    }
    let Some(token) = snapshot.cancel_token else {
        return Ok(None);
    };
    // #5951 P1-1 — the lease is the authority, so its PIN is the token's too.
    // `cancel_active_token` stamps `restart_mode` on the live `CancelToken` and
    // the row only receives a copy, so a row-only check would hand a
    // planned-restart episode to an operator the moment its projection is gone
    // — precisely the rowless case this lane opens. Refuse from the authority.
    if token.restart_mode().is_some() {
        return Err(
            "lease cannot be released: the active episode is pinned by a planned restart".into(),
        );
    }
    let identity = LeaseIdentity {
        provider: provider.as_str().into(),
        channel_id: channel.get(),
        generation: shared.restart.current_generation,
        runtime: shared.token_hash.clone(),
        // #5951 RG1 — a recovery / TUI-direct episode binds no user message
        // (`active_user_message_id` is `None`, because `MessageId::new(0)`
        // panics). Such a lease reports the canonical id 0 instead of refusing:
        // an operator must be able to SEE a turn before deciding about it.
        user_message_id: snapshot.active_user_message_id.map_or(0, |id| id.get()),
        turn_nonce: snapshot
            .active_turn_nonce
            .filter(|nonce| !nonce.is_empty())
            .ok_or("active lease has no episode nonce")?,
        started_at: snapshot
            .turn_started_at
            .ok_or("active lease has no start version")?,
    };
    Ok(Some(ActiveLease {
        identity,
        token,
        mailbox,
    }))
}

pub async fn identity(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Option<LeaseIdentity>, LeaseError> {
    Ok(active_lease(shared, provider, channel, None)
        .await?
        .map(|observed| observed.identity))
}

fn read_inflight(
    provider: &ProviderKind,
    channel: u64,
    strict: bool,
) -> Result<Option<inflight::InflightTurnState>, String> {
    if strict {
        return inflight::load_inflight_state_read_only_result(provider, channel)
            .map_err(|error| format!("inflight observation unavailable: {error}"));
    }
    Ok(inflight::load_inflight_state_read_only(provider, channel))
}

pub fn matching_inflight(
    provider: &ProviderKind,
    expected: &LeaseIdentity,
) -> Result<Option<inflight::InflightTurnState>, String> {
    matching_inflight_for_actor(provider, expected, false)
}

#[cfg(unix)]
pub fn matching_inflight_for_hold_bound(
    provider: &ProviderKind,
    expected: &LeaseIdentity,
) -> Result<Option<inflight::InflightTurnState>, String> {
    matching_inflight_for_actor(provider, expected, true)
}

/// #5951 RG1 — the row is a projection, not the authority, so its ABSENCE is
/// reported as `Ok(None)` rather than refused: that is the rowless lane an
/// operator needs when no automatic path can see the turn any more. A row that
/// exists still has to name this exact episode, and `rebind_origin` (plus a
/// `restart_mode` copy) keeps pinning authority — those stay refusals, reported
/// apart from a plain identity mismatch so an operator can tell the two states
/// apart.
fn matching_inflight_for_actor(
    provider: &ProviderKind,
    expected: &LeaseIdentity,
    strict: bool,
) -> Result<Option<inflight::InflightTurnState>, String> {
    // #5951 P2-1 — read-only: the plain loader rewrites the sidecar under a
    // lock whenever it backfills `finalizer_turn_id`, and inspect is advertised
    // as a non-mutating probe.
    let Some(row) = read_inflight(provider, expected.channel_id, strict)? else {
        return Ok(None);
    };
    // #5951 P1-2 — an episode that bound no user message (id 0) has NO id axis
    // to compare. Its row legitimately carries `user_msg_id == 0`, and
    // `effective_finalizer_turn_id()` then synthesises a non-zero id that can
    // never equal 0, so an unconditional `!=` would reject the episode's own
    // row. Fall back to the nonce axis alone — the same exemption
    // `InflightTurnState::matches_finalizer_turn_id` makes for `expected == 0`.
    let identity_differs = (expected.user_message_id != 0
        && row.effective_finalizer_turn_id() != expected.user_message_id)
        || row.turn_nonce.as_deref() != Some(expected.turn_nonce.as_str());
    if identity_differs {
        return Err("lease cannot be released: inflight identity differs from this episode".into());
    }
    if row.restart_mode.is_some() || row.rebind_origin {
        return Err("lease cannot be released: inflight identity is protected by a planned restart or a rebind origin".into());
    }
    Ok(Some(row))
}

pub async fn release_on(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    request: ReleaseRequest,
) -> Result<serde_json::Value, LeaseError> {
    release_on_actor(shared, provider, channel, request, None, (None, None)).await
}

#[cfg(unix)]
pub async fn identity_for_hold_bound(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    mailbox: &ChannelMailboxHandle,
) -> Result<Option<LeaseIdentity>, String> {
    let lease = active_lease(shared, provider, channel, Some(mailbox))
        .await
        .map_err(|error| error.to_string())?
        .map(|observed| observed.identity);
    if let Some(expected) = lease.as_ref() {
        let _ = matching_inflight_for_hold_bound(provider, expected)?;
    }
    Ok(lease)
}

/// Releases the lease of a proven-terminal turn whose native settlement stalled, only while the
/// mailbox still holds the exact actor its native custody registered for this episode.
#[cfg(unix)]
pub async fn release_stalled_native(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    key: TurnKey,
    actor: &Arc<CancelToken>,
) -> Result<serde_json::Value, LeaseError> {
    let channel = key.channel_id;
    let Some(lease) = active_lease(shared, provider, channel, None).await? else {
        return Ok(serde_json::json!({"released": false, "status": "already_released"}));
    };
    if !Arc::ptr_eq(&lease.token, actor)
        || lease.identity.user_message_id != key.user_msg_id
        || !key.matches_episode_nonce(Some(&lease.identity.turn_nonce))
    {
        return Err("lease is not the stalled native custody actor".into());
    }
    let request = ReleaseRequest {
        expected: lease.identity,
        reason: "native_stall_release".into(),
    };
    let mailbox = Some(&lease.mailbox);
    release_on_actor(
        shared,
        provider,
        channel,
        request,
        mailbox,
        (None, Some(actor.clone())),
    )
    .await
}

#[cfg(unix)]
pub async fn release_for_hold_bound(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    mailbox: &ChannelMailboxHandle,
    expected: LeaseIdentity,
    receipt: std::path::PathBuf,
) -> Result<bool, String> {
    let notice_id = receipt
        .file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.parse().ok())
        .ok_or("invalid hold-bound notice identity")?;
    let request = ReleaseRequest {
        expected,
        reason: "input_hold_bound".into(),
    };
    let response = release_on_actor(
        shared,
        provider,
        channel,
        request,
        Some(mailbox),
        (Some((receipt, notice_id)), None),
    )
    .await
    .map_err(|error| error.to_string())?;
    Ok(response["released"].as_bool() == Some(true))
}

async fn release_on_actor(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    request: ReleaseRequest,
    mailbox: Option<&ChannelMailboxHandle>,
    (hold_bound_receipt, native_stall): (
        Option<(std::path::PathBuf, uuid::Uuid)>,
        Option<Arc<CancelToken>>,
    ),
) -> Result<serde_json::Value, LeaseError> {
    if request.reason.trim().is_empty() {
        return Err("operator reason is required".into());
    }
    // A stalled turn's row clears only after its receipt commits, off this call.
    let row_after_receipt = native_stall.is_some();
    if request.expected.generation != shared.restart.current_generation {
        return Err("runtime generation changed; inspect again".into());
    }
    if request.expected.runtime != shared.token_hash {
        return Err("runtime identity changed; inspect again".into());
    }
    let Some(ActiveLease {
        identity: current,
        token,
        ..
    }) = active_lease(shared, provider, channel, mailbox).await?
    else {
        return Ok(serde_json::json!({"released": false, "status": "already_released"}));
    };
    if current != request.expected {
        return Err("lease changed; inspect again".into());
    }
    let row = matching_inflight_for_actor(provider, &current, mailbox.is_some())?;
    let session = token
        .tmux_session_name()
        .or_else(|| row.as_ref().and_then(|row| row.tmux_session_name.clone()));
    let presence = session.as_deref().and_then(|session| {
        crate::services::discord::turn_presence::activity::operator_boundary::capture(
            channel, session,
        )
    });
    let session_key = row
        .as_ref()
        .and_then(|row| row.session_key.clone())
        .or_else(|| {
            session.as_deref().map(|session| {
                crate::services::discord::adk_session::build_namespaced_session_key(
                    &shared.token_hash,
                    provider,
                    session,
                )
            })
        });
    let provider_preserved = token.turn_nonce() == Some(current.turn_nonce.as_str())
        && (token.herdr_interrupt_state().is_some()
            || token.tmux_session_name().is_some_and(|name| {
                #[cfg(unix)]
                {
                    crate::services::discord::turn_stop::herdr_marked(&name)
                }
                #[cfg(not(unix))]
                {
                    let _ = name;
                    false
                }
            }));
    // The mailbox CAS (`release_turn_lease_if_matches`) binds an exact
    // `MessageId`, and an episode that never bound one has no such key —
    // `MessageId::new(0)` panics. Refuse explicitly instead of releasing an
    // unidentified lease through an unguarded finish.
    if current.user_message_id == 0 {
        return Err(
            "lease cannot be released: episode has no bound message identity for the release CAS"
                .into(),
        );
    }
    let key = TurnKey::new(channel, current.user_message_id, current.generation)
        .with_episode_nonce(Some(&current.turn_nonce));
    let clear_outcome = Arc::new(OnceLock::new());
    let event = TerminalEvent::OperatorRelease(Box::new(OperatorRelease {
        request,
        mailbox: mailbox.cloned(),
        hold_bound_receipt,
        observed_before: Instant::now(),
        clear_outcome: clear_outcome.clone(),
        native_stall,
    }));
    match shared
        .turn_finalizer
        .submit_terminal(
            key,
            provider.clone(),
            event,
            FinalizeContext::bridge(),
            shared.clone(),
        )
        .await
    {
        FinalizeOutcome::Finalized {
            removed_token: Some(_),
            ..
        } => {
            if let Some(presence) = presence {
                presence.commit();
            }
            let session_idle = if let (Some(pool), Some(session_key)) =
                (shared.pg_pool.as_ref(), session_key.as_deref())
            {
                crate::db::dispatched_sessions::idle_released_turn_pg(
                    pool, session_key, provider.as_str(), &current.turn_nonce,
                ).await.map_err(|error| {
                    tracing::warn!(%error, channel_id = channel.get(), "released turn session projection failed");
                    LeaseError::Conflict("lease released but session cleanup failed".into())
                })
            } else {
                Ok(())
            };
            #[cfg(unix)]
            if row_after_receipt
                && let Some(row) = row.as_ref()
                && !row.relay_ownership_only
                && row.channel_id == channel.get()
                && row.user_msg_id == current.user_message_id
            {
                // A proven-terminal stalled release closes the turn through the same
                // idempotent input completion view as normal native completion.
                crate::services::discord::outbound::completed_turn_ledger::o_pending::mark_done(
                    shared,
                    row,
                    MessageId::new(row.user_msg_id),
                    "native_stall_release",
                )
                .await;
            }
            session_idle?;
            if !matches!(
                clear_outcome.get(),
                Some(
                    inflight::GuardedClearOutcome::Cleared | inflight::GuardedClearOutcome::Missing
                )
            ) && !(row_after_receipt && clear_outcome.get().is_none())
            {
                return Err(LeaseError::Conflict(format!(
                    "lease released but inflight cleanup is incomplete ({:?}); provider preserved",
                    clear_outcome.get()
                )));
            }
            // `rebind_origin` has no in-memory counterpart, so a release that
            // cleared no row could not observe it. Report that instead of
            // implying every pin was checked.
            Ok(serde_json::json!({
                "released": true,
                "status": "operator_released",
                "settlement": "operator_released",
                "provider_preserved": provider_preserved,
                "provider_terminal_confirmed": false,
                "rebind_pin_verified": matches!(
                    clear_outcome.get(),
                    Some(inflight::GuardedClearOutcome::Cleared)
                ),
            }))
        }
        _ if active_lease(shared, provider, channel, mailbox)
            .await?
            .is_none() =>
        {
            Ok(serde_json::json!({"released": false, "status": "already_released"}))
        }
        _ => Err("lease changed before release committed; inspect again".into()),
    }
}

impl SharedData {
    pub(super) fn retire_captured_row(
        self: &Arc<Self>,
        provider: &ProviderKind,
        channel: ChannelId,
        row: &inflight::InflightTurnState,
        nonce: Option<&str>,
    ) -> inflight::GuardedClearOutcome {
        let expected = inflight::InflightTurnIdentity::from_state(row);
        let channel = channel.get();
        #[cfg(not(unix))]
        return inflight::clear_inflight_state_for_captured_episode(
            provider, channel, &expected, nonce,
        );
        #[cfg(unix)]
        {
            use inflight::clear_store::identity::clear_inflight_state_for_captured_episode_with;
            let mut anchor = None;
            let stage = |current: &inflight::InflightTurnState| {
                if provider != &ProviderKind::Claude
                    || current
                        .hosted_execution_nonce
                        .as_deref()
                        .is_none_or(str::is_empty)
                {
                    return true;
                }
                current.channel_id == channel
                    && self.stage_native_placeholder(provider, current, &mut anchor)
            };
            let cleared = clear_inflight_state_for_captured_episode_with(
                provider, channel, &expected, nonce, stage,
            );
            if cleared == inflight::GuardedClearOutcome::Cleared
                && let Some(id) = anchor
            {
                self.retry_native_placeholder(channel, id);
            }
            cleared
        }
    }
}

impl OperatorRelease {
    /// Clear a projection that appeared after the rowless check ONLY while its
    /// nonce still names this episode; anything else belongs to a successor.
    pub fn clear_late_projection(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel_id: ChannelId,
        turn_nonce: &str,
        strict: bool,
    ) -> inflight::GuardedClearOutcome {
        match read_inflight(provider, channel_id.get(), strict) {
            Ok(Some(row)) if row.turn_nonce.as_deref() == Some(turn_nonce) => {
                shared.retire_captured_row(provider, channel_id, &row, Some(turn_nonce))
            }
            Ok(_) => inflight::GuardedClearOutcome::Missing,
            Err(_) => inflight::GuardedClearOutcome::IoError,
        }
    }

    /// Exact mailbox CAS precedes inflight cleanup, notification and audit.
    pub async fn claim(
        &self,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        key: TurnKey,
    ) -> Option<FinishTurnResult> {
        let observed = active_lease(shared, provider, key.channel_id, self.mailbox.as_ref())
            .await
            .ok()
            .flatten()?;
        if observed.identity != self.request.expected
            || self
                .native_stall
                .as_ref()
                .is_some_and(|actor| !Arc::ptr_eq(actor, &observed.token))
        {
            return None;
        }
        let strict = self.mailbox.is_some();
        let row = matching_inflight_for_actor(provider, &self.request.expected, strict).ok()?;
        // `MessageId::new(0)` panics and an unbound episode carries no CAS key.
        // `release_on` already refuses id 0 before building the `TurnKey`, so
        // this is unreachable from the HTTP lane; it is the guard for a direct
        // `claim` caller, and `claim_refuses_unbound_message_id_without_panic`
        // exercises exactly that entry.
        if key.user_msg_id == 0 {
            return None;
        }
        let handle = observed.mailbox;
        if strict && !is_current_actor(shared, key.channel_id, &handle) {
            return None;
        }
        let commit = self.hold_bound_commit(shared, provider, key, row.as_ref());
        #[cfg(unix)]
        let commit = match &self.native_stall {
            Some(_) => {
                let (shared, provider) = (shared.clone(), provider.clone());
                let still_terminal = move || {
                    super::watcher_backstop_turn_is_terminal(&shared, key, &provider, false)
                };
                row.as_ref().filter(|_| still_terminal())?;
                #[cfg(any(test, feature = "test-support"))]
                pause_stall_release().await;
                Some(crate::services::turn_orchestrator::ReleaseCommit::Verify(
                    Box::new(move || {
                        still_terminal()
                            .then_some(())
                            .ok_or_else(|| "late output after the stall proof".into())
                    }),
                ))
            }
            None => commit,
        };
        let result = handle
            .release_turn_lease_if_matches(
                observed.token,
                MessageId::new(key.user_msg_id),
                self.request.expected.turn_nonce.clone(),
                self.observed_before,
                crate::services::discord::queue_persistence_context(
                    shared,
                    provider,
                    key.channel_id,
                ),
                commit,
            )
            .await;
        if let Some(error) = &result.persistence_error {
            tracing::warn!(channel_id = key.channel_id.get(), %error, "operator lease release refused");
        }
        result.removed_token.as_ref()?;
        handle.recovery_done().mark_done();
        if self.native_stall.is_some() {
            return Some(result);
        }
        let cleared = if let Some(outcome) = self.clear_outcome.get() {
            *outcome
        } else {
            self.clear_projection(shared, provider, key, row.as_ref(), strict)
        };
        let _ = self.clear_outcome.set(cleared);
        #[cfg(any(test, feature = "test-support"))]
        pause_operator_claim().await;
        tracing::warn!(channel_id = key.channel_id.get(), turn_id = key.user_msg_id,
            turn_nonce = %self.request.expected.turn_nonce, generation = key.generation,
            reason = %self.request.reason, inflight_clear = ?cleared,
            settlement = "operator_released", provider_terminal_confirmed = false,
            "operator_turn_lease_released");
        Some(result)
    }

    fn clear_projection(
        &self,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        key: TurnKey,
        row: Option<&inflight::InflightTurnState>,
        strict: bool,
    ) -> inflight::GuardedClearOutcome {
        match row {
            Some(row) => shared.retire_captured_row(
                provider,
                key.channel_id,
                row,
                Some(&self.request.expected.turn_nonce),
            ),
            // #5951 P2-3 — a row appearing between the rowless check and the
            // CAS is THIS episode's late projection (a stream tick persist),
            // not a successor's: no successor can start until the CAS above
            // released the lease. Sweep it, but only while it still names this
            // episode, so a successor that did start keeps its own row.
            None => Self::clear_late_projection(
                shared,
                provider,
                key.channel_id,
                &self.request.expected.turn_nonce,
                strict,
            ),
        }
    }

    fn hold_bound_commit(
        &self,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        key: TurnKey,
        row: Option<&inflight::InflightTurnState>,
    ) -> Option<crate::services::turn_orchestrator::ReleaseCommit> {
        #[cfg(unix)]
        {
            let (receipt, notice_id) = self.hold_bound_receipt.clone()?;
            let shared = shared.clone();
            let provider = provider.clone();
            let nonce = self.request.expected.turn_nonce.clone();
            let outcome = self.clear_outcome.clone();
            let expected = row.map(inflight::InflightTurnIdentity::from_state);
            Some(
                crate::services::turn_orchestrator::ReleaseCommit::HoldBound {
                    notice_id,
                    apply: Box::new(move || {
                        #[cfg(any(test, feature = "test-support"))]
                        if HOLD_BOUND_COMMIT_INTERRUPT.with(|slot| slot.take())
                            == Some(key.channel_id.get())
                        {
                            return Err(
                                "hold-bound commit interrupted after control admission".into()
                            );
                        }
                        let mut anchor = None;
                        let cleared = inflight::clear_store::identity::commit_hold_bound_release(
                            &provider,
                            key.channel_id.get(),
                            (key.user_msg_id, &nonce),
                            expected.as_ref(),
                            &receipt,
                            |current| {
                                current.channel_id == key.channel_id.get()
                                    && shared.stage_native_placeholder(
                                        &provider,
                                        current,
                                        &mut anchor,
                                    )
                            },
                        )?;
                        if let Some(id) = anchor {
                            shared.retry_native_placeholder(key.channel_id.get(), id);
                        }
                        let _ = outcome.set(cleared);
                        Ok(())
                    }),
                },
            )
        }
        #[cfg(not(unix))]
        {
            let _ = (shared, provider, key, row);
            None
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static STALL_RELEASE_PAUSE: std::cell::RefCell<Option<ClaimPause>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(unix, any(test, feature = "test-support")))]
async fn pause_stall_release() {
    let pause = STALL_RELEASE_PAUSE.with(|slot| slot.borrow().clone());
    if let Some(pause) = pause {
        pause.0.notify_one();
        pause.1.notified().await;
    }
}

#[cfg(any(test, feature = "test-support"))]
pub type ClaimPause = Arc<(tokio::sync::Notify, tokio::sync::Notify)>;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static OPERATOR_CLAIM_PAUSE: std::cell::RefCell<Option<ClaimPause>> = const { std::cell::RefCell::new(None) };
    pub static HOLD_BOUND_COMMIT_INTERRUPT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
async fn pause_operator_claim() {
    let pause = OPERATOR_CLAIM_PAUSE.with(|slot| slot.borrow().clone());
    if let Some(pause) = pause {
        pause.0.notify_one();
        pause.1.notified().await;
    }
}
