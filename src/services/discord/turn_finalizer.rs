//! EPIC #3016 — Single-authority `TurnFinalizer`.
//!
//! Finalization used to be a distributed handshake (`mailbox_finish_turn`
//! called from ~17 sites, a per-handle `mailbox_finalize_owed` CAS, ≥10
//! `global_active` decrement sites) whose races caused the recurring "turn
//! never finalizes / inflight stuck" bug. This module is ONE actor that OWNS
//! the side-effects of finalize as an atomic, exactly-once unit: (1) inflight
//! clear (honouring `PlannedRestartSkipped`), (2) mailbox cancel_token release
//! via `mailbox_finish_turn`, (3) `global_active` decrement gated on
//! `removed_token.is_some()`, (4) the trailing terminal side-effects (watchdog
//! override clear, `dispatch_thread_parents` retain,
//! `dispatch_role_overrides` cleanup).
//!
//! Exactly-once is decided in one place — the actor task's `Terminal` handling
//! — via a per-turn ledger phase gate (`Pending → Finalizing → Finalized`)
//! inside a single task, so no CAS arbitrates who finalizes. Because
//! `mailbox_finish_turn` is idempotent and the counter decrement is gated on
//! `removed_token.is_some()`, a double-finalize is a harmless no-op — never an
//! underflow, never a double Discord notice.

use std::{collections::HashMap, panic::AssertUnwindSafe, sync::Arc, time::Duration};

use futures::FutureExt;
use serenity::model::id::ChannelId;
// `tokio::time::Instant` (not `std::time::Instant`) so deadlines respect the
// paused/virtual test clock and the production `interval` clock alike.
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::services::discord::inflight::RelayOwnerKind;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::policy_close::{Point, PolicyRetain, PolicyStage};

use super::SharedData;

#[cfg(unix)]
pub mod active_supply;
pub mod actor_state;
mod channel_lanes;
#[cfg(unix)]
pub mod native_control;
#[cfg(unix)]
pub mod native_effects;
#[cfg(unix)]
pub mod native_prepare;
use actor_state::{panic_payload_summary, resolve_ledger_key};
pub mod cleanup;
mod completion_admission;
mod completion_admission_actor;
pub(in crate::services::discord) mod completion_signal;
pub mod episode;
pub mod finalize;
mod finalize_context;
mod guarded_finish_residue;
pub mod reconcile;
pub mod terminal_handler;
pub mod transcript_lines;
pub use cleanup::SyntheticClaimSnapshot;
// #3479 r9: completion-signal enum + pure derivation extracted; re-exported so
// the `completion_signal_state` method and the watcher-backstop re-check below
// reference them unqualified, byte-identical.
use self::actor_state::{FinalizeMsg, LedgerEntry, PendingCompletionAdmission, Phase};
#[cfg(test)]
use self::completion_admission::CompletionAdmission;
pub use self::completion_admission::CompletionAdmissionPlan;
use self::completion_admission::publish_claimed_queue_eligible;
use self::completion_admission_actor::{
    apply_pending_completion_admission, handle_completion_admission_message,
    note_mailbox_release_after_finalize, take_exact_pending_completion_admission,
};
pub use self::completion_signal::{CompletionSignal, completion_signal_from_transcript};
use self::episode::TerminalEvidence;
pub use self::episode::{PolicyCloseIntent, claim_normal_episode};
pub use self::guarded_finish_residue::{GuardedFinishResidue, handle_idle_queue_guard_skip};
// #3894: per-submission finalize context extracted; re-exported so external
// submit sites + the routed in-file call sites reference `FinalizeContext`
// unqualified, byte-identical.
pub use self::finalize_context::FinalizeContext;
// #3894: the finalize side-effect chokepoint extracted; re-imported so
// `handle_terminal` + the reconcile/backstop child call it byte-identically.
use self::finalize::do_finalize;
#[cfg(any(test, feature = "test-support"))]
pub use self::finalize::do_finalize_with_release as do_finalize_with_release_for_test;
// #3894: the timer-driven reconcile/backstop cluster extracted; re-imported so
// the actor loop's reconcile `select!` arm stays byte-identical.
use self::reconcile::reconcile;
use self::terminal_handler::{handle_policy_close, handle_terminal};

/// How often the reconciler `Tick` fires to re-check deadline-armed
/// gate-timeout entries and garbage-collect the ledger.
const RECONCILE_INTERVAL: Duration = Duration::from_millis(1000);

/// Bounded backstop for a gate-timeout whose pane is still busy and whose
/// relay owner is still alive. The reconciler finalizes once the pane
/// quiesces, the owner dies, OR this deadline elapses — seconds, NOT the
/// 1800s placeholder-sweeper horizon the old silent SKIP deferred to (the
/// hosted-TUI pre-submit busy guard remains the correctness floor).
const GATE_BACKSTOP: Duration = Duration::from_secs(8);

/// Keep finalized admission authority beyond the longest bounded retry lineage.
/// Busy follow-up admission may settle up to five minutes after mailbox release;
/// retaining ten minutes also covers delayed Discord 429 handling without making
/// stale entries permanent. Pending pre-ledger edges use the same lifetime.
const COMPLETION_ADMISSION_TTL: Duration = Duration::from_secs(10 * 60);

/// Identity carried by a submission. The ledger key is the FULL identity
/// (`channel_id`, `generation`, `user_msg_id`) so two SEQUENTIAL turns in the
/// same channel are distinct entries — a finalized turn-1 must NOT swallow
/// turn-2's terminal as `AlreadyFinalized` (stuck-channel bug). A channel-only
/// terminal (`user_msg_id == 0`, recovery/orphan paths) collapses onto the
/// channel's single live entry (see `resolve_ledger_key`), never a literal 0.
#[derive(Clone, Copy, Debug)]
pub struct TurnKey {
    pub(in crate::services::discord) episode: Option<[u8; 32]>,
    pub channel_id: ChannelId,
    /// 0 == "unknown identity" (recovery/orphan paths): resolved to the
    /// channel's single live entry instead of a literal-0 key.
    pub user_msg_id: u64,
    pub generation: u64,
}

impl TurnKey {
    pub fn new(channel_id: ChannelId, user_msg_id: u64, generation: u64) -> Self {
        Self {
            episode: None,
            channel_id,
            user_msg_id,
            generation,
        }
    }

    /// Bind only identity captured by this producer, never a later live turn.
    pub fn with_episode_nonce(mut self, nonce: Option<&str>) -> Self {
        self.episode = Some(episode::episode_fingerprint(nonce));
        self
    }

    pub fn matches_episode_nonce(self, nonce: Option<&str>) -> bool {
        self.episode
            .is_none_or(|expected| expected == episode::episode_fingerprint(nonce))
    }

    /// The literal full-identity key for this turn. The finalize ledger keys on
    /// this `LedgerKey` so channel-only (`user_msg_id == 0`) recovery/orphan
    /// terminals collapse onto the same live entry.
    pub fn exact_key(&self) -> LedgerKey {
        LedgerKey {
            episode: self.episode,
            channel_id: self.channel_id,
            generation: self.generation,
            user_msg_id: self.user_msg_id,
        }
    }
}

/// The exact ledger match: channel + restart generation + user message id.
/// Full identity so sequential same-channel turns never collide.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct LedgerKey {
    pub(in crate::services::discord) episode: Option<[u8; 32]>,
    pub(in crate::services::discord) channel_id: ChannelId,
    pub(in crate::services::discord) generation: u64,
    pub(in crate::services::discord) user_msg_id: u64,
}

/// #3016 S1 (read-only): does the channel's `generation` have a live
/// (non-`Finalized`) ledger entry whose relay owner is the watcher? Pure read;
/// the actor's `QueryWatcherPending` arm calls this without mutating the ledger.
/// #3016 phase-5b1: reachable in production via `has_live_watcher_pending`
/// (wired into the `bridge_handoff_finds_watcher_handle` invariant).
fn ledger_has_live_watcher_pending(
    ledger: &HashMap<LedgerKey, LedgerEntry>,
    channel_id: ChannelId,
    generation: u64,
) -> bool {
    ledger.iter().any(|(lk, entry)| {
        lk.channel_id == channel_id
            && lk.generation == generation
            && entry.phase != Phase::Finalized
            && entry.relay_owner == RelayOwnerKind::Watcher
    })
}

/// Channel-only collapse over an explicit candidate set: callers pass their own
/// `(LedgerKey, is_terminal)` pairs and get the identical finalized-guard /
/// single-live-entry semantics as the finalizer's in-line `HashMap` walk above,
/// without duplicating the subtle ambiguity rule.
///
/// - A real `user_msg_id` uses its exact key.
/// - A channel-only id collapses onto the single non-terminal entry ONLY when
///   exactly one live entry exists and no terminal entry exists for the same
///   channel/generation (ambiguous otherwise → route to the literal orphan key,
///   a no-op for the caller).
pub(in crate::services::discord) fn resolve_channel_only<'a>(
    key: TurnKey,
    candidates: impl Iterator<Item = (&'a LedgerKey, bool)> + Clone,
) -> LedgerKey {
    if key.user_msg_id != 0 {
        return key.exact_key();
    }
    let channel_has_terminal = candidates.clone().any(|(lk, is_terminal)| {
        lk.channel_id == key.channel_id
            && lk.generation == key.generation
            && is_terminal
            && key
                .episode
                .is_none_or(|episode| lk.episode == Some(episode))
    });
    if channel_has_terminal {
        return key.exact_key();
    }
    let mut live_matches = candidates.into_iter().filter(|(lk, is_terminal)| {
        lk.channel_id == key.channel_id
            && lk.generation == key.generation
            && !*is_terminal
            && key
                .episode
                .is_none_or(|episode| lk.episode == Some(episode))
    });
    let Some((only_live, _)) = live_matches.next() else {
        return key.exact_key();
    };
    if live_matches.next().is_some() {
        return key.exact_key();
    }
    *only_live
}

/// Every actor submits ONE of these terminal events. The finalizer's ledger
/// gate decides exactly-once. Phase 1 wires the variants the bridge/watcher
/// terminals need (Phases 2-3); the remaining sweeper/recovery variants land
/// in Phase 4 and are listed here so the matrix is explicit.
#[derive(Clone, Debug)]
pub enum TerminalEvent {
    /// Normal completion — bridge or watcher relayed (or intentionally
    /// suppressed) terminal output and the turn is done.
    Complete,
    /// Physical hosted execution ended; settle its captured mailbox without provider output.
    #[cfg(unix)]
    HostTerminated,
    /// `/!stop`, reaction, watchdog. `mark_completion_cleanup()` is skipped
    /// (the cancel is a real mid-stream stop) but `cancelled.store(true)`
    /// still fires.
    Cancel,
    /// #2293/#2780 hosted-TUI quiescence gate. `pane_quiescent == Some(false)`
    /// with a still-alive relay owner is the ONLY event that defers: it arms a
    /// bounded deadline and the reconciler finalizes when the precondition
    /// clears or the deadline elapses. Replaces the silent watcher SKIP.
    GateTimeout { pane_quiescent: Option<bool> },
    /// No output owner and an empty response — finalize once and emit the
    /// observability event from inside the finalizer.
    #[allow(dead_code)]
    // #3034: handled by the finalizer + tested, but not yet emitted in prod.
    RelayMiss,
}

/// #3646 OBSERVATION-ONLY: stable wire string for the `finalizer_ledger_owner`
/// event's `terminal_event` field (avoids leaking `GateTimeout`'s inner struct
/// into the payload via `Debug`).
impl TerminalEvent {
    pub(in crate::services::discord) fn is_mute_settlement(&self) -> bool {
        match self {
            #[cfg(unix)]
            Self::HostTerminated => true,
            _ => false,
        }
    }
}

fn terminal_event_kind_str(event: &TerminalEvent) -> &'static str {
    match event {
        TerminalEvent::Complete => "complete",
        #[cfg(unix)]
        TerminalEvent::HostTerminated => "host_terminated",
        TerminalEvent::Cancel => "cancel",
        TerminalEvent::GateTimeout { .. } => "gate_timeout",
        TerminalEvent::RelayMiss => "relay_miss",
    }
}

/// Outcome of a terminal submission. The submitter uses this to decide whether
/// it owns the post-finalize bookkeeping (it performed the one finalize) or
/// must do nothing (someone else already finalized this turn).
pub enum FinalizeOutcome {
    /// This submission performed the one finalize.
    Finalized {
        removed_token: Option<Arc<CancelToken>>,
        has_pending: bool,
        mailbox_online: bool,
    },
    /// Another actor already finalized this turn; the submitter must do
    /// nothing (no counter touch, no Discord notice, no re-relay).
    AlreadyFinalized,
    /// Gate-timeout with a still-busy pane and a live relay owner — recorded
    /// with a bounded deadline; the reconciler will finalize when the
    /// precondition clears.
    Deferred,
}

/// Result of a policy close; only `Settled` and `DuplicateConfirmed` mean its turn was released.
#[derive(Debug)]
pub enum PolicyCloseOutcome {
    Settled,
    DuplicateConfirmed,
    Superseded,
    Retained(PolicyRetain),
    Unconfirmed(PolicyStage),
}

pub struct TurnFinalizer {
    lanes: channel_lanes::ChannelLanes,
    guarded_finish_residues: guarded_finish_residue::GuardedFinishResidues,
}

impl TurnFinalizer {
    pub fn spawn() -> Arc<Self> {
        Arc::new(Self {
            lanes: channel_lanes::ChannelLanes::on_current_runtime(),
            guarded_finish_residues: Default::default(),
        })
    }

    /// Arms the next finalize side-effect run on this thread to panic.
    #[cfg(any(test, feature = "test-support"))]
    pub fn arm_finalize_panic_for_test() {
        test_panic_hook::arm_in_finalize_once();
    }

    pub(in crate::services::discord) fn note_mailbox_released(
        &self,
        key: TurnKey,
        shared: Arc<SharedData>,
    ) {
        self.lanes
            .send(key.channel_id, FinalizeMsg::MailboxReleased { key, shared });
    }

    pub fn note_terminal_projection_settled(
        &self,
        key: TurnKey,
        allow_queue: bool,
        shared: Arc<SharedData>,
    ) {
        self.lanes.send(
            key.channel_id,
            FinalizeMsg::TerminalProjectionSettled {
                key,
                allow_queue,
                shared,
            },
        );
    }

    pub fn note_terminal_disposition_settled(
        &self,
        key: TurnKey,
        allow_queue: bool,
        shared: Arc<SharedData>,
    ) {
        self.lanes.send(
            key.channel_id,
            FinalizeMsg::TerminalDispositionSettled {
                key,
                allow_queue,
                shared,
            },
        );
    }

    /// Submit a terminal event and await the exactly-once decision. Returns
    /// `AlreadyFinalized` if another actor already finalized this turn.
    pub async fn submit_terminal(
        &self,
        key: TurnKey,
        provider: ProviderKind,
        event: TerminalEvent,
        ctx: FinalizeContext,
        shared: Arc<SharedData>,
    ) -> FinalizeOutcome {
        self.submit_terminal_with_claim_snapshot(key, provider, event, ctx, None, shared)
            .await
    }

    /// #3350 codex r1-1: `submit_terminal` carrying the submit-time row
    /// snapshot for the #3303 DeferredClaim marker ensure. Watcher submitters
    /// clear the row BEFORE submitting, so `do_finalize`'s row re-load proves
    /// nothing for their turns — the pre-clear snapshot is the identity
    /// evidence. The idempotent, reaction-free ensure runs HERE, before the
    /// exactly-once gate: an `AlreadyFinalized` loser's snapshot still ensures
    /// (the winner may have finalized row/snapshot-less; gates: cleanup.rs).
    pub async fn submit_terminal_with_claim_snapshot(
        &self,
        key: TurnKey,
        provider: ProviderKind,
        event: TerminalEvent,
        ctx: FinalizeContext,
        claim_snapshot: Option<SyntheticClaimSnapshot>,
        shared: Arc<SharedData>,
    ) -> FinalizeOutcome {
        self.submit_terminal_evidence(
            key,
            provider,
            event,
            ctx,
            TerminalEvidence::from_snapshot(claim_snapshot),
            shared,
        )
        .await
    }

    /// #3016 S1 (PURE, READ-ONLY): the structural completion signal for a turn,
    /// derived solely from the provider's on-disk JSONL transcript — a
    /// stateless read that never touches the ledger or actor channel.
    ///
    /// Unlike the idle-queue drain's LENIENT `jsonl_strict_terminator_idle`
    /// (whole "Idle-class" family — correct for "ready for input?" but WRONG
    /// for "did THIS turn end?", since a completed `agent_message` right before
    /// a tool call is mid-turn), this applies the STRICTER turn-END terminator:
    /// gate on `provider_runtime_has_structured_jsonl_turn_state`, then
    /// `jsonl_turn_end_terminator_idle`, which accepts ONLY the authoritative
    /// per-provider turn terminator (Codex `turn.completed`; Claude `result` /
    /// `system{turn_duration|stop_hook_summary}`). Non-JSONL runtime →
    /// `Unknown`; terminator found → `Done`; else → `PausedLive`.
    ///
    /// #3016 S3 (Concern 3): intentionally NO `turn_start_offset` param. The
    /// turn-END reverse scan is relay-offset-independent by construction, and
    /// TURN-correctness is guaranteed at the call site (the watcher fresh-idle
    /// decision pins the finalize id from a pre-cleanup inflight snapshot —
    /// `pinned_finalize_user_msg_id` /
    /// `committed_completion_is_stale_for_newer_turn`); an offset param here
    /// could only be silently ignored. Wired into
    /// `watcher_fresh_idle_finalize_decision` — Done → finalize, PausedLive →
    /// defer, Unknown → legacy flag-gated.
    pub fn completion_signal_state(
        &self,
        provider: &ProviderKind,
        runtime_kind: Option<crate::services::agent_protocol::RuntimeHandoffKind>,
        transcript_path: &std::path::Path,
    ) -> CompletionSignal {
        completion_signal_from_transcript(provider, runtime_kind, transcript_path)
    }

    /// #3016 S1 (A2-banked, READ-ONLY): whether the channel's `generation` has a
    /// live (non-`Finalized`) ledger entry owned by the watcher. Routes a
    /// read-only `QueryWatcherPending` through the actor (the ledger is owned by
    /// the actor task) and awaits the answer; it mutates nothing. If the actor
    /// task is gone (teardown) it returns `false`. #3016 phase-5b1: wired into
    /// the `bridge_handoff_finds_watcher_handle` invariant (`turn_bridge/mod.rs`)
    /// in place of the legacy `mailbox_finalize_owed.load()` consumer.
    pub async fn has_live_watcher_pending(&self, channel_id: ChannelId, generation: u64) -> bool {
        let (ack, rx) = oneshot::channel();
        let query = FinalizeMsg::QueryWatcherPending {
            channel_id,
            generation,
            ack,
        };
        if !self.lanes.send_if_open(channel_id, query) {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    #[cfg(unix)]
    pub async fn pending_channels_for_health(
        &self,
    ) -> Option<std::collections::HashSet<ChannelId>> {
        self.lanes.pending_channels().await
    }
}

/// The single owning task. Owns the ledger and a NON-owning cached handle to
/// `SharedData`, and drives the reconcile timer in the same task via `select!`
/// so the deadline-armed gate-timeout finalize fires deterministically (no
/// cross-task nudge ordering to reason about).
async fn actor_loop(mut inbox: channel_lanes::LaneInbox) {
    let mut ledger: HashMap<LedgerKey, LedgerEntry> = HashMap::new();
    let mut pending_admission: HashMap<LedgerKey, PendingCompletionAdmission> = HashMap::new();
    // A `Weak` (NOT `Arc`) so the actor never keeps `SharedData` alive: the
    // cycle would otherwise be SharedData → Arc<TurnFinalizer> → sender →
    // actor → cached Arc<SharedData>, leaking the whole runtime across a
    // provider restart. The reconcile pass upgrades on demand; if the upgrade
    // fails the runtime is shutting down and there is nothing left to finalize.
    let mut cached_shared: Option<std::sync::Weak<SharedData>> = None;
    let mut reconcile_timer =
        tokio::time::interval_at(Instant::now() + RECONCILE_INTERVAL, RECONCILE_INTERVAL);
    reconcile_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            maybe_msg = inbox.rx.recv() => {
                let Some(msg) = maybe_msg else { break };
                if let Some(shared) = msg.shared() {
                    cached_shared = Some(shared);
                }
                match msg {
                    msg @ FinalizeMsg::Start { .. } => {
                        actor_state::handle_start(msg, &mut ledger, &mut pending_admission);
                    }
                    msg @ (FinalizeMsg::MailboxReleased { .. }
                    | FinalizeMsg::TerminalProjectionSettled { .. }
                    | FinalizeMsg::TerminalDispositionSettled { .. }) => {
                        handle_completion_admission_message(
                            &mut ledger,
                            &mut pending_admission,
                            msg,
                        );
                    }
                    FinalizeMsg::Terminal {
                        key,
                        provider,
                        event,
                        ctx,
                        evidence,
                        shared,
                        ack,
                    } => {
                        // #3866: the actor is a single, never-respawned task that
                        // owns finalize for the whole process. The crate unwinds
                        // (not `panic = "abort"`), so without this guard ONE panic
                        // in a finalize side-effect would silently kill the loop
                        // and every subsequent turn would fall through to
                        // `AlreadyFinalized` (placeholder stuck / final answer
                        // never delivered) for the rest of the process lifetime.
                        // Contain the per-message handler: a caught panic logs and
                        // resolves the ack as `AlreadyFinalized` so the submitter
                        // does not hang, and the loop survives to finalize the next
                        // turn.
                        let outcome = match actor_state::contain_panic(handle_terminal(
                            &mut ledger,
                            &mut pending_admission,
                            key,
                            provider,
                            event,
                            ctx,
                            *evidence,
                            &shared,
                        ))
                        .await
                        {
                            Ok(outcome) => outcome,
                            Err(_) => FinalizeOutcome::AlreadyFinalized,
                        };
                        let _ = ack.send(outcome);
                    }
                    FinalizeMsg::PolicyClose {
                        intent,
                        shared,
                        ack,
                    } => {
                        let trace = intent.request.trace.clone();
                        trace.note(Point::Dequeued, 1);
                        // Test seam: the dequeued close is lost before processing, its ACK with it.
                        #[cfg(any(test, feature = "test-support"))]
                        {
                            use crate::services::turn_orchestrator::policy_close::test_hooks;
                            if trace.lost(test_hooks::Loss::Dequeued) {
                                trace.not_run(test_hooks::Branch::Lost);
                                continue;
                            }
                        }
                        let work = handle_policy_close(&mut ledger, *intent, &shared);
                        #[cfg(any(test, feature = "test-support"))]
                        let work = trace.settled(work);
                        let outcome = work.await;
                        // Test seam: the committed close's ACK alone is lost.
                        #[cfg(any(test, feature = "test-support"))]
                        if trace.lost(crate::services::turn_orchestrator::policy_close::test_hooks::Loss::Ack) {
                            continue;
                        }
                        let _ = ack.send(outcome);
                    }
                    #[cfg(unix)]
                    FinalizeMsg::QueryHealthPending(ack) => {
                        let _ = ack.send(
                            !pending_admission.is_empty()
                                || ledger.values().any(|entry| entry.phase != Phase::Finalized),
                        );
                    }
                    // #3016 S1: pure read of the actor-owned ledger — no mutation.
                    FinalizeMsg::QueryWatcherPending {
                        channel_id,
                        generation,
                        ack,
                    } => {
                        let pending =
                            ledger_has_live_watcher_pending(&ledger, channel_id, generation);
                        let _ = ack.send(pending);
                    }
                }
            }
            _ = reconcile_timer.tick() => {
                if let Some(shared) = cached_shared.as_ref().and_then(std::sync::Weak::upgrade) {
                    // #3866: the reconcile arm runs the SAME finalize side-effect
                    // surface as the Terminal arm — the gate-timeout deadline
                    // backstop and the watcher far-backstop both drive
                    // `run_backstop_finalize -> do_finalize`. Guarding ONLY the
                    // Terminal arm left this path naked: a panic in a backstop
                    // finalize (or in the proven-terminal probe / lease reclaim /
                    // GC) would unwind the single never-respawned actor and
                    // silently kill finalize for the rest of the process. Contain
                    // the whole reconcile pass exactly like `handle_terminal`.
                    // `do_finalize` is ALSO guarded inside `run_backstop_finalize`
                    // (so a mid-finalize panic still flips the entry
                    // Finalizing->Finalized and is never left stuck); this outer
                    // guard additionally contains the non-finalize reconcile
                    // surface and keeps the loop alive.
                    if let Err(payload) = AssertUnwindSafe(reconcile(
                        inbox.channel,
                        &mut ledger,
                        &mut pending_admission,
                        &shared,
                    ))
                        .catch_unwind()
                        .await
                    {
                        tracing::error!(
                            panic = %panic_payload_summary(payload.as_ref()),
                            "TurnFinalizer reconcile panicked; actor loop contained the panic \
                             and stays alive (#3866)"
                        );
                    }
                    if ledger.is_empty()
                        && pending_admission.is_empty()
                        && !shared
                            .turn_finalizer
                            .guarded_finish_residues()
                            .contains_key(&inbox.channel)
                        && inbox.retire_if_empty()
                    {
                        break;
                    }
                }
            }
        }
    }
}

/// Exactly-once gate + immediate-finalize / deferral decision. Runs inside the
/// actor task, so the check-and-set on `Phase` needs no synchronization.
/// #3866: test-only one-shot panic injection. A test arms the next
/// `handle_terminal` to panic so the live actor loop (single-threaded test
/// runtime → same thread as the spawned actor task) exercises the real
/// `catch_unwind` containment path.
#[cfg(any(test, feature = "test-support"))]
mod test_panic_hook {
    use std::cell::Cell;

    thread_local! {
        #[cfg(any(test, feature = "test-support"))]
        static ARMED: Cell<bool> = const { Cell::new(false) };
        // #3866: a SEPARATE one-shot fired from INSIDE `do_finalize` (after the
        // caller flipped the entry Pending->Finalizing), so a test can prove the
        // caught-panic path resets the entry instead of leaving it stuck
        // `Finalizing`. The top-of-`handle_terminal` arm panics BEFORE any ledger
        // mutation and so under-proves the reset (the original #3866 test).
        static ARMED_IN_FINALIZE: Cell<bool> = const { Cell::new(false) };
    }

    /// Arm the next (and only the next) `handle_terminal` to panic at the TOP,
    /// before `resolve_ledger_key` / the phase flip — exercises only the actor
    /// loop's outer guard (no ledger mutation runs).
    #[cfg(test)]
    pub(super) fn arm_once() {
        ARMED.with(|a| a.set(true));
    }

    /// Arm the next (and only the next) `do_finalize` to panic — fired AFTER the
    /// caller flipped the entry to `Finalizing`, so the test exercises the
    /// reset-to-`Finalized` repair on BOTH the terminal and reconcile/backstop
    /// paths (both run `do_finalize`).
    pub(super) fn arm_in_finalize_once() {
        ARMED_IN_FINALIZE.with(|a| a.set(true));
    }

    /// Consume the one-shot arm and panic if set.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn maybe_panic() {
        if ARMED.with(|a| a.replace(false)) {
            panic!("injected finalize side-effect panic (#3866 test)");
        }
    }

    /// Consume the one-shot `do_finalize` arm and panic if set.
    pub(super) fn maybe_panic_in_finalize() {
        if ARMED_IN_FINALIZE.with(|a| a.replace(false)) {
            panic!("injected do_finalize side-effect panic after phase flip (#3866 test)");
        }
    }
}

/// Arms this thread's next `do_finalize` to panic, so a caller outside the finalizer can drive a
/// terminal that is acknowledged `AlreadyFinalized` with its token still held.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) fn arm_finalize_panic_once_for_test() {
    test_panic_hook::arm_in_finalize_once();
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
pub(super) mod tests {
    pub(in crate::services::discord) use super::test_support::with_isolated_runtime_root;
    use super::*;
    use std::sync::atomic::Ordering;

    fn key(ch: u64) -> TurnKey {
        TurnKey::new(ChannelId::new(ch), 1, 0)
    }

    /// #3866: a panic inside a single `handle_terminal` must NOT kill the actor
    /// task. The next turn must still finalize. Without the `catch_unwind`
    /// guard in the actor loop the spawned task would unwind and die, so the
    /// second turn below would hang on its ack `oneshot` (the actor never
    /// replies) — the test would time out instead of observing `Finalized`.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn panic_in_handle_terminal_does_not_kill_actor_loop() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();

            // First turn: arm the one-shot panic so this finalize unwinds inside
            // the actor task.
            let k1 = key(3866);
            fin.register_start(k1, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);
            test_panic_hook::arm_once();
            let first = fin
                .submit_terminal(
                    k1,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            // The caught panic resolves the ack as `AlreadyFinalized` (not a
            // hang) — the submitter survives too.
            assert!(
                matches!(first, FinalizeOutcome::AlreadyFinalized),
                "panicking finalize should resolve the ack as AlreadyFinalized (not hang)"
            );

            // Second, independent turn: the actor loop must still be alive and
            // finalize it normally. If the panic had killed the task this await
            // would hang forever (the start-paused runtime would stall).
            shared.restart.global_active.store(1, Ordering::Relaxed);
            let k2 = key(38661);
            fin.register_start(k2, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);
            let second = fin
                .submit_terminal(
                    k2,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(second, FinalizeOutcome::Finalized { .. }),
                "actor loop must survive the earlier panic and finalize the next turn"
            );
        })
        .await;
    }

    /// #3866 (Finding 2 / 3a): a panic INSIDE `do_finalize` — fired AFTER the
    /// caller flipped the entry `Pending -> Finalizing` — must NOT leave the
    /// ledger entry stuck in `Finalizing`. A stuck `Finalizing` entry is never
    /// GC'd (reconcile reaps only `Finalized`) and never re-finalized (every
    /// backstop/probe gates on `Pending`), so it would leak forever and keep
    /// reporting the channel as a live watcher-pending turn. The earlier
    /// top-of-`handle_terminal` panic test arms BEFORE any ledger mutation, so it
    /// cannot prove this repair. Here the caught panic must reset the entry to
    /// `Finalized` (observed via `has_live_watcher_pending` flipping false), the
    /// actor loop must survive, and a same-channel follow-up turn must finalize.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn panic_inside_do_finalize_resets_stuck_finalizing_entry() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();
            let ch = ChannelId::new(38662);
            let generation = 0;

            // A live, watcher-owned turn.
            let k1 = TurnKey::new(ch, 11, generation);
            fin.register_start(k1, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);
            tokio::task::yield_now().await;
            assert!(
                fin.has_live_watcher_pending(ch, generation).await,
                "the registered watcher turn must start out live/pending"
            );

            // Arm a panic INSIDE do_finalize (after the Finalizing flip) and submit
            // the terminal. The actor flips Pending->Finalizing, calls do_finalize,
            // which panics; the guard contains it and the post-call flip resets the
            // entry to Finalized.
            shared.restart.global_active.store(1, Ordering::Relaxed);
            test_panic_hook::arm_in_finalize_once();
            let first = fin
                .submit_terminal(
                    k1,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(first, FinalizeOutcome::AlreadyFinalized),
                "a panic inside do_finalize must resolve the ack (not hang)"
            );

            // KEY assertion (Finding 2): the entry is reset to Finalized, NOT left
            // stuck Finalizing. A stuck entry would still be reported as a live
            // watcher-pending turn for this channel+generation forever.
            assert!(
                !fin.has_live_watcher_pending(ch, generation).await,
                "after a contained do_finalize panic the entry must be Finalized (not stuck \
                 Finalizing, which would stay watcher-pending forever)"
            );

            // The actor loop survived AND the channel is free: a same-channel
            // follow-up turn (new user_msg_id) still finalizes normally.
            shared.restart.global_active.store(1, Ordering::Relaxed);
            let k2 = TurnKey::new(ch, 22, generation);
            fin.register_start(k2, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);
            let second = fin
                .submit_terminal(
                    k2,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(second, FinalizeOutcome::Finalized { .. }),
                "a same-channel follow-up turn must still finalize after the contained panic"
            );
        })
        .await;
    }

    /// #3866 (Finding 1 / 3b): a panic on the RECONCILE/BACKSTOP finalize path
    /// must be contained too. The original guard wrapped only the Terminal arm, so
    /// a panic in a gate-timeout backstop finalize (driven by the reconcile timer,
    /// NOT a terminal submission) would still unwind and permanently kill the
    /// single never-respawned actor. Here a deferred gate-timeout's deadline
    /// elapses, the reconciler runs the backstop `do_finalize` which panics; the
    /// guard must contain it, reset the entry to Finalized, and keep the loop
    /// alive to finalize a fresh turn.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn panic_on_reconcile_backstop_path_is_contained() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();
            let k = key(38663);
            fin.register_start(k, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);

            // Defer via a busy-pane gate-timeout (arms the backstop deadline).
            let deferred = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::GateTimeout {
                        pane_quiescent: Some(false),
                    },
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(deferred, FinalizeOutcome::Deferred));

            // Arm the panic so the reconciler's backstop do_finalize unwinds, then
            // let the deadline elapse so the reconcile tick fires it. Under
            // start_paused the runtime auto-advances once all tasks idle on timers.
            test_panic_hook::arm_in_finalize_once();
            tokio::time::sleep(GATE_BACKSTOP + RECONCILE_INTERVAL * 3).await;
            tokio::task::yield_now().await;

            // The contained panic reset the deferred entry to Finalized: a late
            // terminal now sees AlreadyFinalized (the ack completing at all proves
            // the actor loop is still alive — a dead actor would hang it forever
            // under the paused runtime).
            let late = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(late, FinalizeOutcome::AlreadyFinalized),
                "the backstop entry must be reset to Finalized after the contained panic"
            );

            // And the loop still finalizes a brand-new, independent turn.
            shared.restart.global_active.store(1, Ordering::Relaxed);
            let k2 = key(386631);
            fin.register_start(k2, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);
            let fresh = fin
                .submit_terminal(
                    k2,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(fresh, FinalizeOutcome::Finalized { .. }),
                "actor loop must survive a reconcile/backstop panic and finalize the next turn"
            );
        })
        .await;
    }

    /// #3274 residual: a terminal loser that receives `AlreadyFinalized` must
    /// still perform identity-guarded active-state cleanup. This models the
    /// bridge/watcher migration gap where the ledger says "done" but the same
    /// turn's mailbox token and durable inflight row survived the winner path.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn already_finalized_loser_cleans_same_turn_mailbox_and_inflight() {
        use crate::services::discord::inflight::{InflightTurnState, save_inflight_state};
        use serenity::model::id::{MessageId, UserId};

        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();
            let ch = ChannelId::new(3274);
            let turn_id = 3274_1001u64;
            let key = TurnKey::new(ch, turn_id, 0);

            fin.register_start(key, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);
            let first = fin
                .submit_terminal(
                    key,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(first, FinalizeOutcome::Finalized { .. }));

            let token = Arc::new(CancelToken::new());
            shared.restart.global_active.store(1, Ordering::Relaxed);
            shared
                .mailbox(ch)
                .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(turn_id))
                .await;
            let inflight = InflightTurnState::new(
                ProviderKind::Claude,
                ch.get(),
                None,
                7,
                turn_id,
                turn_id + 1,
                "prompt".to_string(),
                None,
                Some("AgentDesk-claude-adk-cc-3274".to_string()),
                None,
                None,
                0,
            );
            save_inflight_state(&inflight).expect("persist same-turn inflight");

            let late = fin
                .submit_terminal(
                    key,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;

            assert!(matches!(late, FinalizeOutcome::AlreadyFinalized));
            assert!(
                crate::services::discord::inflight::load_inflight_state(
                    &ProviderKind::Claude,
                    ch.get(),
                )
                .is_none(),
                "AlreadyFinalized loser must clear the matching stale inflight row"
            );
            assert!(
                shared.mailbox(ch).snapshot().await.cancel_token.is_none(),
                "AlreadyFinalized loser must release the matching stale mailbox token"
            );
            assert!(
                token.cancelled.load(Ordering::Relaxed),
                "removed token must be marked cancelled so watchdog observers stop"
            );
            assert_eq!(
                shared.restart.global_active.load(Ordering::Relaxed),
                0,
                "cleanup decrements the active counter exactly when it removes a token"
            );
        })
        .await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn already_finalized_loser_removes_thread_parent_and_kicks_parent_queue() {
        use serenity::model::id::{MessageId, UserId};

        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();
            let parent = ChannelId::new(4_024_260);
            let thread = ChannelId::new(4_024_261);
            let turn_id = 4_024_262u64;
            let key = TurnKey::new(thread, turn_id, 0);

            fin.register_start(key, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);
            let first = fin
                .submit_terminal(
                    key,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(first, FinalizeOutcome::Finalized { .. }));

            shared.dispatch.thread_parents.insert(parent, thread);
            shared.restart.global_active.store(1, Ordering::Relaxed);
            shared
                .mailbox(thread)
                .restore_active_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(7),
                    MessageId::new(turn_id),
                )
                .await;

            let late = fin
                .submit_terminal(
                    key,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;

            assert!(matches!(late, FinalizeOutcome::AlreadyFinalized));
            assert!(
                !shared.dispatch.thread_parents.contains_key(&parent),
                "AlreadyFinalized cleanup must drop the finalized thread's parent mapping"
            );
            assert_eq!(
                shared.restart.deferred_hook_backlog.load(Ordering::Relaxed),
                1,
                "dropping the parent mapping must schedule the parent queue kick"
            );
        })
        .await;
    }

    /// #3274 residual safety: the `AlreadyFinalized` cleanup is keyed to the
    /// terminal's turn id. A stale turn-1 loser must not clear turn-2's active
    /// mailbox token or durable inflight row.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn already_finalized_loser_preserves_newer_turn_active_state() {
        use crate::services::discord::inflight::{InflightTurnState, save_inflight_state};
        use serenity::model::id::{MessageId, UserId};

        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();
            let ch = ChannelId::new(3275);
            let turn1_id = 3275_1001u64;
            let turn2_id = 3275_1002u64;
            let turn1 = TurnKey::new(ch, turn1_id, 0);

            fin.register_start(
                turn1,
                ProviderKind::Claude,
                RelayOwnerKind::Watcher,
                &shared,
            );
            let _ = fin
                .submit_terminal(
                    turn1,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;

            let turn2_token = Arc::new(CancelToken::new());
            shared.restart.global_active.store(1, Ordering::Relaxed);
            shared
                .mailbox(ch)
                .restore_active_turn(
                    turn2_token.clone(),
                    UserId::new(7),
                    MessageId::new(turn2_id),
                )
                .await;
            let turn2_inflight = InflightTurnState::new(
                ProviderKind::Claude,
                ch.get(),
                None,
                7,
                turn2_id,
                turn2_id + 1,
                "turn-2 prompt".to_string(),
                None,
                Some("AgentDesk-claude-adk-cc-3275".to_string()),
                None,
                None,
                0,
            );
            save_inflight_state(&turn2_inflight).expect("persist turn-2 inflight");

            let late = fin
                .submit_terminal(
                    turn1,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;

            assert!(matches!(late, FinalizeOutcome::AlreadyFinalized));
            let snapshot = shared.mailbox(ch).snapshot().await;
            assert!(
                snapshot.cancel_token.is_some(),
                "stale AlreadyFinalized cleanup must not release turn-2's token"
            );
            assert_eq!(
                snapshot.active_user_message_id,
                Some(MessageId::new(turn2_id)),
                "turn-2 must remain the active mailbox owner"
            );
            assert!(
                !turn2_token.cancelled.load(Ordering::Relaxed),
                "turn-2 token must not be marked cancelled by turn-1 cleanup"
            );
            let persisted = crate::services::discord::inflight::load_inflight_state(
                &ProviderKind::Claude,
                ch.get(),
            )
            .expect("turn-2 inflight must survive stale cleanup");
            assert_eq!(persisted.user_msg_id, turn2_id);
            assert_eq!(
                shared.restart.global_active.load(Ordering::Relaxed),
                1,
                "stale cleanup must not decrement the newer live turn"
            );
        })
        .await;
    }

    /// A turn registered with the real `user_msg_id` and a terminal submitted
    /// with the channel-only `user_msg_id == 0` (recovery/orphan path) MUST
    /// resolve to the SAME ledger entry, so the channel-only terminal finalizes
    /// the registered turn and a later real-id terminal loses the exactly-once
    /// gate. Regression for the codex P2: keying on `user_msg_id` would split
    /// them and duplicate the finalize side-effects.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn unknown_user_msg_id_collapses_onto_registered_turn() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();
            let ch = ChannelId::new(606);
            let registered = TurnKey::new(ch, 99_999, 0);
            let channel_only = TurnKey::new(ch, 0, 0);
            fin.register_start(
                registered,
                ProviderKind::Claude,
                RelayOwnerKind::Watcher,
                &shared,
            );

            // Channel-only (id 0) terminal finalizes the registered turn.
            let first = fin
                .submit_terminal(
                    channel_only,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(first, FinalizeOutcome::Finalized { .. }));

            // Real-id terminal now hits the same entry → AlreadyFinalized.
            let second = fin
                .submit_terminal(
                    registered,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(second, FinalizeOutcome::AlreadyFinalized));
        })
        .await;
    }

    /// Two SEQUENTIAL turns in the SAME channel within `FINALIZED_TTL` must be
    /// distinct ledger entries: finalizing turn-1 must NOT make turn-2's
    /// terminal return `AlreadyFinalized` (that would strand turn-2's mailbox
    /// token and re-introduce the stuck-channel bug). Regression for the codex
    /// P1 on the channel-only ledger key.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn sequential_same_channel_turns_each_finalize() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();
            let ch = ChannelId::new(909);
            let turn1 = TurnKey::new(ch, 1001, 0);
            let turn2 = TurnKey::new(ch, 1002, 0);

            fin.register_start(
                turn1,
                ProviderKind::Claude,
                RelayOwnerKind::Watcher,
                &shared,
            );
            let f1 = fin
                .submit_terminal(
                    turn1,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::bridge(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(f1, FinalizeOutcome::Finalized { .. }));

            // turn-2 starts immediately (well within the 60s Finalized TTL) and
            // must finalize on its own, not be swallowed by turn-1's entry.
            fin.register_start(
                turn2,
                ProviderKind::Claude,
                RelayOwnerKind::Watcher,
                &shared,
            );
            let f2 = fin
                .submit_terminal(
                    turn2,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::bridge(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(f2, FinalizeOutcome::Finalized { .. }),
                "turn-2 must finalize independently of turn-1"
            );
        })
        .await;
    }

    /// Cross-turn safety: a STALE channel-only (id-0) terminal arriving after
    /// turn-1 finalized and turn-2 registered must NOT finalize turn-2. The
    /// resolver routes it to the orphan key (because a Finalized entry exists),
    /// leaving turn-2 live so turn-2's own terminal still finalizes it.
    /// Regression for the codex P1 on channel-only resolution.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn stale_channel_only_terminal_does_not_finalize_next_turn() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();
            let ch = ChannelId::new(919);
            let turn1 = TurnKey::new(ch, 2001, 0);
            let turn2 = TurnKey::new(ch, 2002, 0);
            let channel_only = TurnKey::new(ch, 0, 0);

            fin.register_start(
                turn1,
                ProviderKind::Claude,
                RelayOwnerKind::Watcher,
                &shared,
            );
            let _ = fin
                .submit_terminal(
                    turn1,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;

            // turn-2 registers (queued follow-up now live).
            fin.register_start(
                turn2,
                ProviderKind::Claude,
                RelayOwnerKind::Watcher,
                &shared,
            );

            // A STALE id-0 terminal (from turn-1's watcher) arrives. Because a
            // Finalized entry exists AND a different live entry (turn-2) exists,
            // the ambiguous-channel-only guard returns it as a no-op
            // (AlreadyFinalized) WITHOUT running channel-scoped cleanup — so it
            // cannot release turn-2's token.
            let stale = fin
                .submit_terminal(
                    channel_only,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(stale, FinalizeOutcome::AlreadyFinalized),
                "ambiguous stale id-0 terminal must be a no-op"
            );

            // turn-2 is still live: its own terminal finalizes it.
            let f2 = fin
                .submit_terminal(
                    turn2,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(f2, FinalizeOutcome::Finalized { .. }),
                "turn-2 must still be live after the stale id-0 terminal"
            );
        })
        .await;
    }

    /// Repeated gate-timeouts (the watcher submits one per pass while the pane
    /// stays busy) must NOT push the backstop deadline forward — otherwise a
    /// persistently busy pane never finalizes. The deadline is armed once; even
    /// with re-submissions arriving every ~half-backstop, the original deadline
    /// elapses and the reconciler finalizes.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn repeated_gate_timeout_does_not_postpone_backstop() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();
            let k = key(313);
            fin.register_start(k, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);

            // Re-submit gate-timeouts at ~1/3 of the backstop apart, three times,
            // staying UNDER the single backstop window in total. Each is Deferred;
            // critically, the re-submissions must not reset the original deadline.
            let third = GATE_BACKSTOP / 3;
            for _ in 0..3 {
                let d = fin
                    .submit_terminal(
                        k,
                        ProviderKind::Claude,
                        TerminalEvent::GateTimeout {
                            pane_quiescent: Some(false),
                        },
                        FinalizeContext::watcher(),
                        shared.clone(),
                    )
                    .await;
                assert!(matches!(d, FinalizeOutcome::Deferred));
                tokio::time::sleep(third).await;
            }
            // ~GATE_BACKSTOP has now elapsed since the FIRST (and only effective)
            // arming. If re-submissions had postponed it, the deadline would still
            // be ~third away. Sleep a hair more to cross the original deadline and
            // let the reconciler run.
            tokio::time::sleep(GATE_BACKSTOP + RECONCILE_INTERVAL * 2).await;
            tokio::task::yield_now().await;

            let late = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(late, FinalizeOutcome::AlreadyFinalized),
                "the backstop must have finalized despite repeated gate-timeouts"
            );
        })
        .await;
    }

    /// Phase 3 race: the watcher (`FinalizeContext::watcher`) and the bridge
    /// (`FinalizeContext::bridge`) both submit `Complete` for the same turn.
    /// The single-task ledger gate yields exactly one `Finalized` and one
    /// `AlreadyFinalized` regardless of which arrives first — replacing the old
    /// `mailbox_finalize_owed` CAS handoff. The counter is decremented at most
    /// once (no active mailbox turn here, so it stays at 0 either way).
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn bridge_watcher_race_finalizes_exactly_once() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            shared.restart.global_active.store(0, Ordering::Relaxed);
            let fin = TurnFinalizer::spawn();
            let k = key(707);
            fin.register_start(k, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);

            let watcher = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            let bridge = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::bridge(),
                    shared.clone(),
                )
                .await;

            // Exactly one Finalized, exactly one AlreadyFinalized.
            let finalized = [&watcher, &bridge]
                .iter()
                .filter(|o| matches!(o, FinalizeOutcome::Finalized { .. }))
                .count();
            let already = [&watcher, &bridge]
                .iter()
                .filter(|o| matches!(o, FinalizeOutcome::AlreadyFinalized))
                .count();
            assert_eq!(finalized, 1, "exactly one submission performs the finalize");
            assert_eq!(already, 1, "the loser receives AlreadyFinalized");
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
        })
        .await;
    }

    /// Phase 3 gate-timeout then watcher-complete-before-deadline: a
    /// `GateTimeout{Some(false)}` defers, then the watcher submits `Complete`
    /// (pane quiesced) before the backstop elapses → that Complete finalizes
    /// once and the later reconciler tick finds the entry already Finalized, so
    /// no double finalize.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn gate_timeout_then_complete_before_deadline_no_double() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let fin = TurnFinalizer::spawn();
            let k = key(808);
            fin.register_start(k, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);

            let deferred = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::GateTimeout {
                        pane_quiescent: Some(false),
                    },
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(deferred, FinalizeOutcome::Deferred));

            // Pane quiesced: the watcher's next pass submits Complete well before
            // the backstop deadline.
            let complete = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(complete, FinalizeOutcome::Finalized { .. }));

            // Let the backstop elapse; the reconciler must NOT finalize again.
            tokio::time::sleep(GATE_BACKSTOP + RECONCILE_INTERVAL * 3).await;
            tokio::task::yield_now().await;

            let late = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(late, FinalizeOutcome::AlreadyFinalized));
        })
        .await;
    }

    /// Restored/unregistered-watcher gate-timeout (#3016 P2 regression): a
    /// watcher restored after a restart submits `GateTimeout{Some(false)}`
    /// WITHOUT a prior `register_start` (the bridge handoff never ran), so the
    /// ledger entry is created on-demand with `relay_owner == None`. That path
    /// must finalize IMMEDIATELY (not Deferred — no owner will ever drive the
    /// pane to quiescence and the caller discards the outcome while the
    /// `!lifecycle_stage_paused` cleanup block is skipped), AND it must honor
    /// the pending-queue state so a queued follow-up is visible to the
    /// completion-event drain listener:
    ///   * outcome is `Finalized` (the channel does NOT stay stuck), and
    ///   * `removed_token` is `Some` (the active turn's mailbox token is
    ///     released — inflight/mailbox not orphaned), and
    ///   * `has_pending` is `true` (the queued follow-up is surfaced while the
    ///     #4048 completion event schedules its dispatch).
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn restored_unregistered_watcher_gate_timeout_finalizes_and_kicks_off_queue() {
        use crate::services::turn_orchestrator::{Intervention, InterventionMode};
        use serenity::model::id::{MessageId, UserId};

        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            shared.restart.global_active.store(1, Ordering::Relaxed);
            let ch = ChannelId::new(1101);

            // An active turn (live cancel token) so `mailbox_finish_turn` returns
            // `removed_token = Some` — the orphan/restored turn whose token must be
            // released by the immediate finalize.
            let active_token = Arc::new(CancelToken::new());
            shared
                .mailbox(ch)
                .restore_active_turn(active_token.clone(), UserId::new(7), MessageId::new(70))
                .await;
            // A queued soft follow-up behind the active turn so `has_pending` is
            // true; the immediate-no-owner path must surface it for the
            // completion-event queue drain.
            shared
                .mailbox(ch)
                .replace_queue(
                    vec![Intervention {
                        author_id: UserId::new(1),
                        author_is_bot: false,
                        message_id: MessageId::new(71),
                        queued_generation: crate::services::discord::runtime_store::load_generation(
                        ),
                        source_message_ids: vec![MessageId::new(71)],
                        source_message_queued_generations: Vec::new(),
                        source_text_segments: Vec::new(),
                        text: "queued follow-up".to_string(),
                        mode: InterventionMode::Soft,
                        created_at: std::time::Instant::now(),
                        reply_context: None,
                        has_reply_boundary: false,
                        merge_consecutive: false,
                        pending_uploads: Vec::new(),
                    }],
                    super::super::queue_persistence_context(&shared, &ProviderKind::Claude, ch),
                )
                .await;

            let fin = TurnFinalizer::spawn();
            // NOTE: no `register_start` — this is the restored/unregistered watcher.
            // The watcher submits with `FinalizeContext::watcher()` exactly as the
            // tmux_watcher gate-timeout call-site does, and discards the outcome.
            let outcome = fin
                .submit_terminal(
                    TurnKey::new(ch, 0, 0),
                    ProviderKind::Claude,
                    TerminalEvent::GateTimeout {
                        pane_quiescent: Some(false),
                    },
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;

            match outcome {
                FinalizeOutcome::Finalized {
                    removed_token,
                    has_pending,
                    ..
                } => {
                    assert!(
                        removed_token.is_some(),
                        "restored watcher gate-timeout must release the active mailbox token, \
                     not leave it orphaned"
                    );
                    assert!(
                        has_pending,
                        "the queued follow-up must be honored for the completion-event queue drain"
                    );
                }
                other => panic!(
                    "restored/unregistered-watcher gate-timeout must finalize immediately \
                 (not stay stuck), got {:?}",
                    std::mem::discriminant(&other)
                ),
            }
            // Counter decremented exactly once (token was removed).
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
        })
        .await;
    }

    /// #3016 root-cause regression (the escalated [P1] wrong-turn race): a
    /// terminal carrying turn-1's real `user_msg_id` arriving AFTER turn-1
    /// finalized and turn-2 is the live active mailbox turn must NOT release
    /// turn-2's token or decrement `global_active`. The identity-guarded
    /// `mailbox_finish_turn_if_matches` no-ops because the mailbox's active
    /// `user_message_id` (turn-2) does not match the terminal's (turn-1). This
    /// is the channel-scoped-`mailbox_finish_turn` hazard the guard closes:
    /// before this fix, `do_finalize` would have channel-scoped-finished
    /// turn-2's token.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn stale_real_id_terminal_does_not_release_newer_turn_token() {
        use crate::services::turn_orchestrator::{Intervention, InterventionMode};
        use serenity::model::id::{MessageId, UserId};

        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let ch = ChannelId::new(1313);
            let turn1_id = 5001u64;
            let turn2_id = 5002u64;

            // turn-2 is the CURRENT live active turn in the mailbox (a fresh turn
            // that started after turn-1 finalized — its identity is turn2_id).
            let turn2_token = Arc::new(CancelToken::new());
            shared.restart.global_active.store(1, Ordering::Relaxed);
            shared
                .mailbox(ch)
                .restore_active_turn(
                    turn2_token.clone(),
                    UserId::new(7),
                    MessageId::new(turn2_id),
                )
                .await;
            // A queued soft follow-up sits behind turn-2. If the stale terminal
            // surfaced `has_pending`, the bridge could drain THIS message behind the
            // live turn — so the guard-miss path must report no backlog (Codex P2).
            shared
                .mailbox(ch)
                .replace_queue(
                    vec![Intervention {
                        author_id: UserId::new(1),
                        author_is_bot: false,
                        message_id: MessageId::new(5003),
                        queued_generation: crate::services::discord::runtime_store::load_generation(
                        ),
                        source_message_ids: vec![MessageId::new(5003)],
                        source_message_queued_generations: Vec::new(),
                        source_text_segments: Vec::new(),
                        text: "queued behind turn-2".to_string(),
                        mode: InterventionMode::Soft,
                        created_at: std::time::Instant::now(),
                        reply_context: None,
                        has_reply_boundary: false,
                        merge_consecutive: false,
                        pending_uploads: Vec::new(),
                    }],
                    super::super::queue_persistence_context(&shared, &ProviderKind::Claude, ch),
                )
                .await;

            // Channel-scoped routing state that belongs to the LIVE turn-2. A stale
            // turn-1 terminal must not clear any of it (Codex P2 — the trailing
            // side-effects must be skipped when the identity guard misses).
            //   * dispatch_thread_parents is cleaned via `retain(|_, v| *v != ch)`,
            //     so seed an entry whose VALUE is `ch` (a thread routing TO it).
            //   * dispatch_role_overrides is keyed BY `ch`.
            let thread_ch = ChannelId::new(1314);
            let override_ch = ChannelId::new(1315);
            shared.dispatch.thread_parents.insert(thread_ch, ch);
            shared.dispatch.role_overrides.insert(ch, override_ch);

            let fin = TurnFinalizer::spawn();
            // A STALE terminal for turn-1 (its real id) arrives. The finalizer
            // ledger has no entry for it (turn-1's entry was GC'd / never here), so
            // it creates a Pending entry and finalizes — but the identity-guarded
            // mailbox finish must refuse to touch turn-2's token.
            let outcome = fin
                .submit_terminal(
                    TurnKey::new(ch, turn1_id, 0),
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::bridge(),
                    shared.clone(),
                )
                .await;

            match outcome {
                FinalizeOutcome::Finalized {
                    removed_token,
                    has_pending,
                    ..
                } => {
                    assert!(
                        removed_token.is_none(),
                        "stale turn-1 terminal must NOT release turn-2's mailbox token"
                    );
                    // Codex P2: a guarded miss must report NO backlog so the bridge
                    // does not drain a queued soft message behind the live turn-2.
                    assert!(
                        !has_pending,
                        "stale terminal must report no pending backlog (turn-2 owns its queue)"
                    );
                }
                other => panic!(
                    "stale terminal still flows through the ledger gate as Finalized, got {:?}",
                    std::mem::discriminant(&other)
                ),
            }

            // turn-2's token is untouched and the global counter was NOT
            // decremented for a turn this terminal did not own.
            assert!(
                !turn2_token
                    .cancelled
                    .load(std::sync::atomic::Ordering::Relaxed),
                "turn-2 must not be cancelled by a stale turn-1 terminal"
            );
            assert!(
                shared.mailbox(ch).has_active_turn().await.unwrap(),
                "turn-2 must remain the live active turn"
            );
            assert_eq!(
                shared.restart.global_active.load(Ordering::Relaxed),
                1,
                "global_active must not be decremented for the wrong turn"
            );

            // Codex P2: the live turn-2's channel-scoped routing state survives the
            // stale terminal — the guard-missed finalize must skip the trailing
            // side-effects, not corrupt the newer turn's routing/watchdog metadata.
            assert!(
                shared
                    .dispatch
                    .thread_parents
                    .get(&thread_ch)
                    .is_some_and(|v| *v == ch),
                "stale terminal must NOT drop turn-2's dispatch_thread_parents entry"
            );
            assert!(
                shared
                    .dispatch
                    .role_overrides
                    .get(&ch)
                    .is_some_and(|v| *v == override_ch),
                "stale terminal must NOT drop turn-2's dispatch_role_overrides entry"
            );

            // And turn-2 finalizes correctly on its OWN matching terminal.
            let f2 = fin
                .submit_terminal(
                    TurnKey::new(ch, turn2_id, 0),
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::bridge(),
                    shared.clone(),
                )
                .await;
            match f2 {
                FinalizeOutcome::Finalized { removed_token, .. } => {
                    assert!(
                        removed_token.is_some(),
                        "turn-2's own terminal must release turn-2's token"
                    );
                }
                other => panic!(
                    "turn-2 must finalize on its own id, got {:?}",
                    std::mem::discriminant(&other)
                ),
            }
            assert_eq!(
                shared.restart.global_active.load(Ordering::Relaxed),
                0,
                "now turn-2 is finalized exactly once"
            );
        })
        .await;
    }

    /// #3016 Task 1 regression: the guarded inflight clear (the deadline-armed
    /// gate-timeout / restored-watcher backstop, which passes
    /// `clear_inflight = true`) must NOT delete a DIFFERENT (next) turn's
    /// inflight file. A backstop firing with turn-1's identity after turn-2 has
    /// written its inflight must preserve turn-2's inflight — exactly as the
    /// pre-#3016 identity-guarded placeholder sweeper did via
    /// `inflight_state_still_same_turn`.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn guarded_inflight_clear_preserves_next_turn_inflight() {
        use crate::services::discord::inflight::{InflightTurnState, save_inflight_state};

        with_isolated_runtime_root(|| async move {
        let shared = super::super::make_shared_data_for_tests_with_storage(None);
        let ch = ChannelId::new(1414);
        let turn1_id = 6001u64;
        let turn2_id = 6002u64;

        // turn-2 has already written its inflight for this channel (it took
        // over after turn-1 finalized).
        let next = InflightTurnState::new(
            ProviderKind::Claude,
            ch.get(),
            None,
            7,
            turn2_id,
            turn2_id,
            "turn-2 text".to_string(),
            None,
            None,
            None,
            None,
            0,
        );
        save_inflight_state(&next).expect("persist turn-2 inflight for test");

        let fin = TurnFinalizer::spawn();
        // A backstop-style finalize carrying turn-1's identity with
        // `clear_inflight = true` (gate_backstop semantics). It must NOT delete
        // turn-2's inflight because the on-disk id (turn-2) does not match.
        let _ = fin
            .submit_terminal(
                TurnKey::new(ch, turn1_id, 0),
                ProviderKind::Claude,
                TerminalEvent::GateTimeout {
                    pane_quiescent: Some(true),
                },
                FinalizeContext::gate_backstop(),
                shared.clone(),
            )
            .await;

        // turn-2's inflight survives the wrong-turn backstop clear.
        let surviving = crate::services::discord::inflight::load_inflight_state(
            &ProviderKind::Claude,
            ch.get(),
        );
        assert!(
            surviving.is_some_and(|s| s.user_msg_id == turn2_id),
            "guarded inflight clear must preserve turn-2's inflight when finalize carries turn-1's identity"
        );
        }).await;
    }

    /// #3016 Codex P1 regression: an id-0 watcher/recovery terminal that
    /// collapses onto a ledger entry registered with the REAL `user_msg_id`
    /// must finalize under THAT resolved identity (the guarded
    /// `finish_turn_if_matches` path), not the literal id-0 (unguarded
    /// channel-scoped finish). Here the mailbox's active turn was started with a
    /// DIFFERENT id than the registered turn — simulating a stale ledger entry
    /// while a newer turn is live — so the resolved-identity guarded finish must
    /// refuse to release the newer turn's token.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn id0_terminal_uses_resolved_identity_and_spares_newer_turn() {
        use serenity::model::id::{MessageId, UserId};

        with_isolated_runtime_root(|| async move {
        let shared = super::super::make_shared_data_for_tests_with_storage(None);
        let ch = ChannelId::new(1515);
        let registered_id = 7001u64; // the ledger entry's real identity
        let live_active_id = 7002u64; // the DIFFERENT turn live in the mailbox

        // The mailbox's active turn is a NEWER turn (live_active_id), distinct
        // from the ledger's registered identity.
        let live_token = Arc::new(CancelToken::new());
        shared.restart.global_active.store(1, Ordering::Relaxed);
        shared
            .mailbox(ch)
            .restore_active_turn(
                live_token.clone(),
                UserId::new(7),
                MessageId::new(live_active_id),
            )
            .await;

        let fin = TurnFinalizer::spawn();
        // Register the ledger entry under registered_id (a real id). A later
        // id-0 terminal collapses onto THIS entry.
        fin.register_start(
            TurnKey::new(ch, registered_id, 0),
            ProviderKind::Claude,
            RelayOwnerKind::Watcher,
            &shared,
        );

        // id-0 terminal → resolves to the registered entry → finalize_key uses
        // the registered real id → guarded finish, which does NOT match the
        // live newer turn (live_active_id) → token spared.
        let outcome = fin
            .submit_terminal(
                TurnKey::new(ch, 0, 0),
                ProviderKind::Claude,
                TerminalEvent::Complete,
                FinalizeContext::watcher(),
                shared.clone(),
            )
            .await;

        match outcome {
            FinalizeOutcome::Finalized { removed_token, .. } => {
                assert!(
                    removed_token.is_none(),
                    "id-0 terminal resolved to a stale registered id must NOT release the newer live turn's token"
                );
            }
            other => panic!(
                "expected Finalized via the resolved-identity guarded path, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
        assert!(
            !live_token
                .cancelled
                .load(std::sync::atomic::Ordering::Relaxed),
            "the newer live turn must not be cancelled"
        );
        assert!(
            shared.mailbox(ch).has_active_turn().await.unwrap(),
            "the newer live turn must remain active"
        );
        assert_eq!(
            shared.restart.global_active.load(Ordering::Relaxed),
            1,
            "counter must not be decremented for the wrong turn"
        );
        }).await;
    }

    // ----------------------------------------------------------------------
    // #3016 step 1 — (actor × terminal-path) exactly-once finalize matrix.
    //
    // The tests below fill the cells the suite above left uncovered so phase 5
    // (legacy `mailbox_finalize_owed` flag removal) lands behind a complete
    // exactly-once guard. Each asserts the three per-cell invariants:
    //   (1) late/double terminal is `AlreadyFinalized` (no double finalize),
    //   (2) `global_active` never underflows,
    //   (3) the mailbox cancel token is released exactly once (no under- or
    //       over-finalize).
    // These SPECIFY current production behaviour (tests only; no prod change).
    // ----------------------------------------------------------------------

    /// Seed a live active mailbox turn so `mailbox_finish_turn` returns
    /// `removed_token = Some` and assert helpers can verify the release.
    /// Returns the token so the caller can check its `cancelled` flag.
    async fn seed_active_turn(
        shared: &Arc<SharedData>,
        ch: ChannelId,
        user_msg_id: u64,
    ) -> Arc<CancelToken> {
        use serenity::model::id::{MessageId, UserId};
        let token = Arc::new(CancelToken::new());
        shared
            .mailbox(ch)
            .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(user_msg_id))
            .await;
        token
    }

    /// RelayMiss × bridge: a relay-miss terminal on a registered turn finalizes
    /// exactly once, releases the active token, decrements the counter once, and
    /// a late RelayMiss loses the gate. Covers the RelayMiss observability path
    /// (F) of `do_finalize`.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn relay_miss_bridge_finalizes_exactly_once() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let ch = ChannelId::new(2001);
            let tid = 8001u64;
            shared.restart.global_active.store(1, Ordering::Relaxed);
            let token = seed_active_turn(&shared, ch, tid).await;
            let fin = TurnFinalizer::spawn();
            let k = TurnKey::new(ch, tid, 0);
            fin.register_start(k, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);

            let first = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::RelayMiss,
                    FinalizeContext::bridge(),
                    shared.clone(),
                )
                .await;
            match first {
                FinalizeOutcome::Finalized { removed_token, .. } => {
                    assert!(
                        removed_token.is_some(),
                        "relay-miss finalize must release the active turn's token"
                    );
                }
                other => panic!(
                    "relay-miss must finalize, got {:?}",
                    std::mem::discriminant(&other)
                ),
            }
            assert!(
                token.cancelled.load(std::sync::atomic::Ordering::Relaxed),
                "the released token must be marked cancelled"
            );
            assert_eq!(
                shared.restart.global_active.load(Ordering::Relaxed),
                0,
                "counter decremented exactly once"
            );

            let late = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::RelayMiss,
                    FinalizeContext::bridge(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(late, FinalizeOutcome::AlreadyFinalized),
                "late relay-miss must lose the exactly-once gate"
            );
            assert_eq!(
                shared.restart.global_active.load(Ordering::Relaxed),
                0,
                "no underflow on the late relay-miss"
            );
        })
        .await;
    }

    /// Cancel × watcher: a watcher-path cancel finalizes once, releases the
    /// active token (sets `cancelled`) WITHOUT marking completion-cleanup (the
    /// watcher context passes `allow_completion_cleanup = false` and cancel is
    /// gated out anyway), decrements the counter once, and a late Complete loses.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn cancel_watcher_finalizes_and_releases_token() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let ch = ChannelId::new(2004);
            let tid = 8004u64;
            shared.restart.global_active.store(1, Ordering::Relaxed);
            let token = seed_active_turn(&shared, ch, tid).await;
            let fin = TurnFinalizer::spawn();
            let k = TurnKey::new(ch, tid, 0);
            fin.register_start(k, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);

            let cancelled = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Cancel,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            match cancelled {
                FinalizeOutcome::Finalized { removed_token, .. } => {
                    assert!(
                        removed_token.is_some(),
                        "watcher cancel must release the active token"
                    );
                }
                other => panic!(
                    "watcher cancel must finalize, got {:?}",
                    std::mem::discriminant(&other)
                ),
            }
            assert!(
                token.cancelled.load(std::sync::atomic::Ordering::Relaxed),
                "cancel must set the token's cancelled flag"
            );
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);

            let late = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::bridge(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(late, FinalizeOutcome::AlreadyFinalized));
            assert_eq!(
                shared.restart.global_active.load(Ordering::Relaxed),
                0,
                "no underflow after the late complete on a cancelled turn"
            );
        })
        .await;
    }

    /// Reconciler-backstop × deferred gate-timeout (the REAL prod backstop cell):
    /// a `GateTimeout{Some(false)}` with a live relay owner defers (arming the
    /// backstop deadline); once the deadline elapses the reconciler drives the
    /// `gate_backstop()` finalize — the ONLY way `gate_backstop()` is reached in
    /// prod (`reconcile()` always submits `GateTimeout{Some(true)}` through it).
    /// That backstop finalize releases the seeded active turn's token exactly
    /// once, clears the active turn, and decrements the counter once; a late
    /// terminal then loses the gate without underflow.
    ///
    /// (Replaces the former `cancel_gate_backstop_finalizes_exactly_once`, which
    /// injected `TerminalEvent::Cancel` through `gate_backstop()` — an impossible
    /// cell that never occurs in prod and overstated matrix coverage.)
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn reconciler_backstop_finalizes_deferred_gate_timeout_exactly_once() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let ch = ChannelId::new(2005);
            let tid = 8005u64;
            shared.restart.global_active.store(1, Ordering::Relaxed);
            let token = seed_active_turn(&shared, ch, tid).await;
            let fin = TurnFinalizer::spawn();
            let k = TurnKey::new(ch, tid, 0);
            // A live relay owner is what makes `GateTimeout{Some(false)}` defer
            // (arming the backstop) rather than finalize immediately.
            fin.register_start(k, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);

            let deferred = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::GateTimeout {
                        pane_quiescent: Some(false),
                    },
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(deferred, FinalizeOutcome::Deferred),
                "a busy-pane gate-timeout with a live owner must defer to the backstop"
            );
            // The token is still live while the entry is only deferred.
            assert!(
                !token.cancelled.load(std::sync::atomic::Ordering::Relaxed),
                "the deferred turn's token must not be released before the backstop fires"
            );
            assert!(
                shared.mailbox(ch).has_active_turn().await.unwrap(),
                "the active turn must persist while the gate-timeout is only deferred"
            );

            // Sleep past GATE_BACKSTOP. Under `start_paused` the runtime
            // auto-advances the clock once tasks idle on timers, letting the
            // actor's reconcile interval fire and drive the `gate_backstop()`
            // finalize. A couple extra intervals guarantees the pass ran.
            tokio::time::sleep(GATE_BACKSTOP + RECONCILE_INTERVAL * 3).await;
            tokio::task::yield_now().await;

            // The reconciler-backstop finalize released the seeded active turn's
            // token exactly once.
            assert!(
                token.cancelled.load(std::sync::atomic::Ordering::Relaxed),
                "the reconciler backstop must release (cancel) the active turn's token"
            );
            assert!(
                !shared.mailbox(ch).has_active_turn().await.unwrap(),
                "the reconciler backstop must clear the active turn"
            );
            assert_eq!(
                shared.restart.global_active.load(Ordering::Relaxed),
                0,
                "the reconciler backstop decrements the counter exactly once"
            );

            // A late terminal now sees Finalized → AlreadyFinalized, proving the
            // backstop finalized the deferred entry and the gate holds.
            let late = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(
                matches!(late, FinalizeOutcome::AlreadyFinalized),
                "a late terminal after the backstop must lose the exactly-once gate"
            );
            assert_eq!(
                shared.restart.global_active.load(Ordering::Relaxed),
                0,
                "no underflow on the late terminal after the backstop finalize"
            );
        })
        .await;
    }

    /// GateTimeout{None} × watcher: `pane_quiescent == None` is NOT the
    /// `Some(false)` deferral trigger, so it finalizes IMMEDIATELY (like
    /// `Some(true)`) even with a live relay owner. Releases the token once and a
    /// late Complete loses.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn gate_timeout_pane_quiescent_none_watcher_finalizes_now() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let ch = ChannelId::new(2006);
            let tid = 8006u64;
            shared.restart.global_active.store(1, Ordering::Relaxed);
            let token = seed_active_turn(&shared, ch, tid).await;
            let fin = TurnFinalizer::spawn();
            let k = TurnKey::new(ch, tid, 0);
            // Register with a live owner so we PROVE None does not defer the way
            // Some(false) would with an owner present.
            fin.register_start(k, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);

            let outcome = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::GateTimeout {
                        pane_quiescent: None,
                    },
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            match outcome {
                FinalizeOutcome::Finalized { removed_token, .. } => {
                    assert!(
                        removed_token.is_some(),
                        "GateTimeout{{None}} must finalize now and release the token"
                    );
                }
                other => panic!(
                    "GateTimeout{{None}} must finalize immediately (not Deferred), got {:?}",
                    std::mem::discriminant(&other)
                ),
            }
            assert!(token.cancelled.load(std::sync::atomic::Ordering::Relaxed));
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);

            let late = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            assert!(matches!(late, FinalizeOutcome::AlreadyFinalized));
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
        })
        .await;
    }

    /// Watcher→bridge handoff double-terminal: the watcher submits Complete
    /// (finalizing the turn) and the bridge then submits its own Complete for the
    /// SAME turn (the post-handoff straggler). Exactly one Finalized, the loser
    /// is AlreadyFinalized, the token releases once, and the counter decrements
    /// exactly once. This is the sequential handoff complement to the concurrent
    /// `bridge_watcher_race_finalizes_exactly_once`.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn watcher_then_bridge_handoff_double_terminal_exactly_once() {
        with_isolated_runtime_root(|| async move {
            let shared = super::super::make_shared_data_for_tests_with_storage(None);
            let ch = ChannelId::new(2009);
            let tid = 8009u64;
            shared.restart.global_active.store(1, Ordering::Relaxed);
            let token = seed_active_turn(&shared, ch, tid).await;
            let fin = TurnFinalizer::spawn();
            let k = TurnKey::new(ch, tid, 0);
            fin.register_start(k, ProviderKind::Claude, RelayOwnerKind::Watcher, &shared);

            let watcher = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::watcher(),
                    shared.clone(),
                )
                .await;
            let bridge = fin
                .submit_terminal(
                    k,
                    ProviderKind::Claude,
                    TerminalEvent::Complete,
                    FinalizeContext::bridge(),
                    shared.clone(),
                )
                .await;

            assert!(
                matches!(watcher, FinalizeOutcome::Finalized { .. }),
                "the first (watcher) submission performs the finalize"
            );
            assert!(
                matches!(bridge, FinalizeOutcome::AlreadyFinalized),
                "the post-handoff bridge straggler loses the gate"
            );
            assert!(token.cancelled.load(std::sync::atomic::Ordering::Relaxed));
            assert_eq!(
                shared.restart.global_active.load(Ordering::Relaxed),
                0,
                "the counter decremented exactly once across the handoff"
            );
        })
        .await;
    }

    #[test]
    fn channel_only_resolve_refuses_multi_live_collapse() {
        let ch = ChannelId::new(4243);
        let generation = 0u64;
        let live_a = LedgerKey {
            episode: None,
            channel_id: ch,
            generation,
            user_msg_id: 1001,
        };
        let live_b = LedgerKey {
            user_msg_id: 1002,
            ..live_a
        };
        let zero_key = TurnKey::new(ch, 0, generation);
        let candidates = [
            (&live_a, /* is_terminal */ false),
            (&live_b, /* is_terminal */ false),
        ];

        assert_eq!(
            resolve_channel_only(zero_key, candidates.iter().copied()),
            zero_key.exact_key(),
            "an id-0 terminal with multiple live candidates must not pick a HashMap-arbitrary entry"
        );
    }

    // =======================================================================
    // #3016 S1 — read-only watcher-pending probes. (#3479 r9: the
    // completion-signal derivation tests moved to the `completion_signal`
    // child module alongside the enum + pure fn they exercise.)
    // Additive, dead until S3/S4; these prove the read-only contract now.
    // =======================================================================

    // =======================================================================
    // #3041 P1-1 — LIVE watcher-terminal-delivery lease wiring tests.
    // =======================================================================
    mod delivery_lease_p1_1 {
        use super::super::TurnKey;
        // `make_shared_data_for_tests_with_storage` lives in the discord module
        // (mod.rs), three module hops up from here (p1_1 → tests → turn_finalizer
        // → discord). `with_isolated_runtime_root` is in the parent `tests` mod.
        use super::super::super::make_shared_data_for_tests_with_storage;
        use super::with_isolated_runtime_root;
        #[cfg(unix)]
        use crate::services::discord::LeaseOutcome;
        use crate::services::discord::{DeliveryLeaseKey, LeaseHolder};
        #[cfg(unix)]
        use crate::services::provider::ProviderKind;
        use serenity::model::id::ChannelId;

        fn watcher(id: u64) -> LeaseHolder {
            LeaseHolder::Watcher { instance_id: id }
        }

        fn lease_key(ch: ChannelId, user_msg_id: u64) -> DeliveryLeaseKey {
            DeliveryLeaseKey::from(TurnKey::new(ch, user_msg_id, 0))
        }

        /// Watcher acquire-contention (B2): two watcher instances race to acquire
        /// the SAME turn/range on one channel; exactly one acquires (and would
        /// send), the other is rejected and must skip its duplicate send.
        #[tokio::test(flavor = "current_thread", start_paused = true)]
        async fn watcher_acquire_contention_admits_one_holder() {
            with_isolated_runtime_root(|| async move {
                let shared = make_shared_data_for_tests_with_storage(None);
                let ch = ChannelId::new(7002);
                let lease = shared.delivery_lease(ch);
                let turn = lease_key(ch, 22);

                let w1 = watcher(1);
                let w2 = watcher(2);
                // First watcher acquires for [0,32).
                assert!(lease.try_acquire(turn.clone(), w1, 0, 32, u64::MAX));
                // Replacement watcher's acquire for the SAME turn/range loses
                // while w1 still holds it (B2: it must NOT re-acquire+re-emit).
                assert!(
                    !lease.try_acquire(turn, w2, 0, 32, u64::MAX),
                    "B2: a second watcher cannot acquire the live lease"
                );
                // No offset advanced yet (nothing committed).
                assert_eq!(shared.committed_relay_offset(ch), 0);
            })
            .await;
        }

        /// Issue 1 (HIGH) — acquire-time SELF-RECLAIM of a dead holder, the REAL
        /// black-hole path: a holder `try_acquire`s and then "dies" (never
        /// commits/releases) on a cold path where NO finalizer `Terminal` message
        /// ever cached `SharedData`. Without acquire-time self-reclaim a
        /// replacement watcher would B2-skip the stuck `Leased` lease forever
        /// (permanent black-hole). This asserts the REAL fix: a replacement
        /// reclaims the EXPIRED lease at acquire time and SUCCEEDS — WITHOUT any
        /// finalizer actor, `SharedData`, or reconcile tick involved. It also
        /// asserts a NON-expired live lease still B2-skips (single-holder, §5.2).
        #[tokio::test(flavor = "current_thread", start_paused = true)]
        async fn watcher_inline_acquire_reclaims_dead_holder_without_terminal() {
            with_isolated_runtime_root(|| async move {
                use std::sync::{
                    Arc,
                    atomic::{AtomicU64, Ordering},
                };
                let ch = ChannelId::new(7007);
                let clock = Arc::new(AtomicU64::new(0));
                let lease = crate::services::discord::DeliveryLeaseCell::with_clock_for_test(
                    ch,
                    Arc::clone(&clock),
                );
                let turn = lease_key(ch, 101);
                let take = |holder| lease.acquire(turn.clone(), holder, 0, 40, 200);
                let dead = lease.acquire(turn.clone(), watcher(1), 0, 40, 100).unwrap();
                clock.store(99, Ordering::Release);
                assert!(take(watcher(2)).is_none());
                clock.store(100, Ordering::Release);
                let replacement = take(watcher(3)).expect("acquire replaces an expired holder");
                assert!(replacement.issued_after_for_test(dead));
                assert!(!lease.release(dead));
            })
            .await;
        }

        /// Issue 2 (HIGH) — the inline commit advances `confirmed_end_offset`
        /// SYNCHRONOUSLY by the time control returns to the caller (no
        /// actor-deferral window). This replicates the EXACT in-watcher inline
        /// sequence (`cell.commit(Delivered)` then `advance_watcher_confirmed_end`)
        /// and asserts the offset is already advanced with NO `.await` on any
        /// actor in between — closing the #3143 duplicate window the deferred
        /// actor-commit had reopened.
        // `advance_watcher_confirmed_end` lives in the `#[cfg(unix)] mod tmux`;
        // this test drives it directly, so it is unix-only.
        #[cfg(unix)]
        #[tokio::test(flavor = "current_thread", start_paused = true)]
        async fn watcher_inline_commit_advances_offset_synchronously() {
            with_isolated_runtime_root(|| async move {
                let shared = make_shared_data_for_tests_with_storage(None);
                let ch = ChannelId::new(7008);
                let lease = shared.delivery_lease(ch);
                let turn = lease_key(ch, 202);
                let h = watcher(1);

                let epoch = lease
                    .acquire(turn, h, 0, 96, u64::MAX)
                    .expect("watcher lease");
                assert_eq!(
                    shared.committed_relay_offset(ch),
                    0,
                    "no advance before commit"
                );

                // The INLINE production sequence: synchronous cell commit, then
                // (on Delivered) the synchronous offset advance — NO actor await.
                let committed = lease.commit(epoch, LeaseOutcome::Delivered);
                assert!(committed, "fresh lease commits");
                crate::services::discord::outbound::delivery_record::advance_watcher_confirmed_end(
                    &shared,
                    &ProviderKind::Claude,
                    ch,
                    "p1-1-inline-session",
                    96,
                    "test:watcher_inline_commit_advances_offset_synchronously",
                );

                // By the time control returns here — with no actor round-trip in
                // between — the offset is ALREADY advanced. There is no window in
                // which `committed_relay_offset` still reads the old value.
                assert_eq!(
                    shared.committed_relay_offset(ch),
                    96,
                    "inline commit+advance moves confirmed_end_offset synchronously \
                     (no actor-deferral duplicate window)"
                );

                assert!(!lease.commit(epoch, LeaseOutcome::Delivered));
                assert_eq!(shared.committed_relay_offset(ch), 96);

                // Inline same-holder release returns the cell to Unleased.
                assert!(
                    lease.release(epoch),
                    "inline release frees the committed cell for the next turn"
                );
            })
            .await;
        }
    }

    // ===================================================================
    // #3016 phase-5a — reconciler watcher-owned `register_start` far-backstop.
    //
    // Actor × terminal-path matrix (#3140 guard discipline):
    //   * watcher-owned, content delivered but UNTERMINATED → finalized by the
    //     backstop after the deadline, no flag needed;
    //   * paused-live past the deadline → NOT finalized (no over-finalize);
    //   * JSONL Done terminal → finalizes PROMPTLY even with the backstop armed;
    //   * exactly-once → no double-finalize when both a terminal and the
    //     backstop window apply.
    // ===================================================================

    mod channel_isolation {
        use super::*;
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within, recv_within};
        use serenity::model::id::{MessageId, UserId};

        struct BridgeTurn {
            key: TurnKey,
            token: Arc<CancelToken>,
        }

        async fn start_bridge_turn(
            shared: &Arc<SharedData>,
            channel: u64,
            message: u64,
        ) -> BridgeTurn {
            let key = TurnKey::new(
                ChannelId::new(channel),
                message,
                shared.restart.current_generation,
            );
            let token = Arc::new(CancelToken::new());
            assert!(
                crate::services::discord::mailbox_try_start_turn(
                    shared,
                    key.channel_id,
                    token.clone(),
                    UserId::new(7),
                    MessageId::new(key.user_msg_id),
                )
                .await
            );
            shared.restart.global_active.fetch_add(1, Ordering::Relaxed);
            shared
                .turn_finalizer
                .register_start_with_completion_admission(
                    key,
                    ProviderKind::Codex,
                    RelayOwnerKind::None,
                    CompletionAdmissionPlan::Immediate,
                    shared,
                );
            BridgeTurn { key, token }
        }

        async fn finish_bridge_turn(shared: &Arc<SharedData>, key: TurnKey) -> FinalizeOutcome {
            shared
                .turn_finalizer
                .submit_terminal_with_claim_snapshot(
                    key,
                    ProviderKind::Codex,
                    TerminalEvent::Complete,
                    FinalizeContext::bridge(),
                    None,
                    shared.clone(),
                )
                .await
        }

        fn released(outcome: &FinalizeOutcome, turn: &BridgeTurn) -> bool {
            matches!(
                outcome,
                FinalizeOutcome::Finalized { removed_token: Some(token), .. }
                    if Arc::ptr_eq(token, &turn.token)
            )
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn bridge_settlement_waiting_on_one_channel_holds_no_other_channel() {
            let _runtime = crate::config::TestRuntimeRootGuard::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            let a = start_bridge_turn(&shared, 9_054_100, 9_054_101).await;
            let b = start_bridge_turn(&shared, 9_054_200, 9_054_201).await;

            let (release, gate) = std::sync::mpsc::channel::<()>();
            let (entered, holding) = oneshot::channel();
            let mailbox = shared.mailbox(a.key.channel_id);
            let held = tokio::spawn(async move {
                mailbox
                    .v2_request(move |_| {
                        let _ = entered.send(());
                        recv_within(&gate, WAIT_CAP);
                        Ok(())
                    })
                    .await
            });
            await_within(holding, WAIT_CAP).await.unwrap();

            let mut first = Box::pin(finish_bridge_turn(&shared, a.key));
            assert!(futures::poll!(first.as_mut()).is_pending());
            let second =
                tokio::time::timeout(Duration::from_secs(10), finish_bridge_turn(&shared, b.key))
                    .await;
            let waiting = futures::poll!(first.as_mut()).is_pending();
            release.send(()).unwrap();
            held.await.unwrap().unwrap();
            let first = if waiting {
                await_within(first, WAIT_CAP).await
            } else {
                panic!("A settled while its mailbox was held");
            };

            assert!(
                second.is_ok_and(|outcome| released(&outcome, &b)),
                "B's bridge settlement waited for A's mailbox"
            );
            assert!(released(&first, &a));
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
            for turn in [&a, &b] {
                assert!(matches!(
                    finish_bridge_turn(&shared, turn.key).await,
                    FinalizeOutcome::AlreadyFinalized
                ));
            }
        }

        #[tokio::test(flavor = "current_thread", start_paused = true)]
        async fn a_channel_settles_again_after_its_idle_actor_retired() {
            with_isolated_runtime_root(|| async {
                let shared = crate::services::discord::make_shared_data_for_tests();
                for message in [9_054_301, 9_054_302] {
                    let turn = start_bridge_turn(&shared, 9_054_300, message).await;
                    assert!(released(
                        &finish_bridge_turn(&shared, turn.key).await,
                        &turn
                    ));
                    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
                    tokio::time::sleep(COMPLETION_ADMISSION_TTL + RECONCILE_INTERVAL * 3).await;
                    assert!(
                        !shared
                            .turn_finalizer
                            .lanes
                            .lanes
                            .contains_key(&turn.key.channel_id)
                    );
                }
            })
            .await;
        }
    }
}
