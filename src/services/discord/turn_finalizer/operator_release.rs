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

use crate::services::discord::turn_finalizer::TurnKey;
use crate::services::discord::{SharedData, adk_session::build_namespaced_session_key, inflight};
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

#[cfg(any(test, feature = "test-support"))]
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

pub(super) fn release_session_key(
    token_hash: &str,
    provider: &ProviderKind,
    row: Option<&inflight::InflightTurnState>,
    session: Option<&str>,
) -> Option<String> {
    row.and_then(|row| row.session_key.clone())
        .or_else(|| session.map(|name| build_namespaced_session_key(token_hash, provider, name)))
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
            use inflight::clear_store::identity::clear_episode_with;
            let mut anchor = None;
            let stage = |current: &inflight::InflightTurnState| {
                if provider != &ProviderKind::Claude || current.native_execution().is_none() {
                    return true;
                }
                current.channel_id == channel
                    && self.stage_native_placeholder(provider, current, &mut anchor)
            };
            let cleared = clear_episode_with(provider, channel, |_| expected, nonce, stage);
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
        if observed.identity != self.request.expected {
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
