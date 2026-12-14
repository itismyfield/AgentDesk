//! #5176 — cancel succeeds only when mailbox foreground ownership is released.
//!
//! Before this module the three cancel surfaces (`/stop`, the cancel API, the
//! stale-turn reconciler) all defined success as "an interrupt was delivered or
//! deliberately skipped". That definition is exactly inverted for the failure it
//! was supposed to cover. When the mailbox anchors a foreground turn whose
//! runtime is already gone, there is nothing left to interrupt, so the stop
//! delivery layer reports `decision=skip_pre_generation` and every caller above
//! it reports success — while the mailbox keeps the foreground slot forever and
//! every queued user message stays locked behind it.
//!
//! `skip_pre_generation` is not the exception to the zombie case; it IS the
//! zombie case. So the skip must drive a release rather than suppress one.
//!
//! The dangerous direction is the opposite one: releasing the foreground slot of
//! a turn that is genuinely running would abandon live work and let a second turn
//! start on top of it. The release is therefore gated on a conjunction of three
//! INDEPENDENT pieces of terminal evidence, each sourced from a different
//! authority:
//!
//! 1. the mailbox itself says the anchored token was already `cancelled`
//!    (someone asked for this turn to stop; we never release an uncancelled turn),
//! 2. the persistent inflight-turn record for this provider/channel is absent
//!    (no turn-bridge loop owns this turn), and
//! 3. legacy tmux proves termination via a missing pane or `ReadyForInput` from `tmux_turn_liveness`.
//!    Local Herdr `/stop` requires the token's own provider terminal or its exact execution's exit.
//!
//! A live turn fails (2) — it has an inflight record — and typically fails (3)
//! as well. Ambiguous or unprobeable panes resolve to `LiveOrAmbiguous`, which
//! fails (3). Every hold path is reported with the specific evidence that held
//! it, so an operator never has to guess which gate refused.

use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::services::provider::{CancelToken, ProviderKind};
pub use crate::services::stale_turn_reconciler::{InflightEpisodeIdentity, InflightEpisodeLookup};
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;

pub(in crate::services::discord) use super::host_liveness::terminal_evidence_allows_mailbox_release;
pub use super::host_liveness::tui_structurally_idle;

use super::SharedData;

/// Terminal evidence gathered at one cancel boundary. Deliberately plain data:
/// the decision itself is a pure function so both directions (release the
/// zombie / keep the live turn) are unit-testable without a tmux pane, a
/// mailbox actor, or an inflight file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ZombieForegroundEvidence {
    /// The mailbox still anchors a foreground turn (`cancel_token.is_some()`).
    pub mailbox_holds_active_turn: bool,
    /// The anchored token has already been flipped to `cancelled`.
    pub active_turn_cancelled: bool,
    /// A persistent inflight-turn record exists for this provider/channel.
    pub inflight_state_present: bool,
    /// Some(true) proves terminal evidence; None means no usable evidence was measured.
    pub tui_structurally_idle: Option<bool>,
}

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum ZombieForegroundVerdict {
        /// All three independent terminal evidences agree: release the anchor.
        Release => "release",
        /// Nothing to release — the mailbox is already idle.
        HoldNoActiveTurn => "hold_no_active_turn",
        /// The anchored turn was never cancelled; releasing it would abandon
        /// live work that nobody asked to stop.
        HoldTurnNotCancelled => "hold_turn_not_cancelled",
        /// A turn-bridge loop still owns this turn.
        HoldInflightPresent => "hold_inflight_present",
        /// The provider pane is streaming, or could not be probed.
        HoldTuiNotIdle => "hold_tui_not_idle",
    }
    pub const fn as_str(self) -> &'static str
);

impl ZombieForegroundVerdict {
    pub const fn is_release(self) -> bool {
        matches!(self, Self::Release)
    }
}

/// The whole guard, as a pure function.
///
/// Evaluation order is chosen so the reported hold reason is the STRONGEST
/// evidence against releasing: an inflight record outranks a busy pane, because
/// a busy pane can be a sibling process while an inflight record is this turn's
/// own liveness claim.
pub(in crate::services::discord) fn classify_zombie_foreground(
    evidence: ZombieForegroundEvidence,
) -> ZombieForegroundVerdict {
    if terminal_evidence_allows_mailbox_release(
        evidence.mailbox_holds_active_turn,
        evidence.active_turn_cancelled,
        evidence.inflight_state_present,
        evidence.tui_structurally_idle,
    ) {
        return ZombieForegroundVerdict::Release;
    }
    if !evidence.mailbox_holds_active_turn {
        return ZombieForegroundVerdict::HoldNoActiveTurn;
    }
    if !evidence.active_turn_cancelled {
        return ZombieForegroundVerdict::HoldTurnNotCancelled;
    }
    if evidence.inflight_state_present {
        return ZombieForegroundVerdict::HoldInflightPresent;
    }
    if evidence.tui_structurally_idle != Some(true) {
        return ZombieForegroundVerdict::HoldTuiNotIdle;
    }
    // Dead by construction. Staying total keeps the P0 relay cancel path free of
    // a panic point, and the fall-through HOLDS rather than releasing: reaching
    // it can only mean a conjunct was added above without its negation arm, i.e.
    // evidence this function cannot account for — and unaccounted evidence is
    // fail-closed everywhere else in #5068. `debug_assert!` makes that loud in
    // tests; release builds hold and retry on the next tick.
    debug_assert!(
        false,
        "classify_zombie_foreground negation chain is not exhaustive"
    );
    ZombieForegroundVerdict::HoldTuiNotIdle
}

/// What a cancel surface actually accomplished at the mailbox.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ZombieForegroundReleaseOutcome {
    pub verdict: Option<ZombieForegroundVerdict>,
    /// `true` only when this call took the foreground anchor away from the
    /// mailbox. This — not "an interrupt was sent" — is cancel success.
    pub released: bool,
    /// Queued interventions still parked behind the released anchor.
    pub queue_depth_after: usize,
    /// A deferred kickoff was armed so the survived queue is promoted rather
    /// than left parked behind a now-idle mailbox.
    pub queue_kickoff_scheduled: bool,
}

impl ZombieForegroundReleaseOutcome {
    pub fn verdict_str(&self) -> &'static str {
        self.verdict
            .map_or("not_probed", ZombieForegroundVerdict::as_str)
    }
}

/// #5176 — which persistent inflight-turn record, if any, still claims this
/// tmux session? The stale-turn reconciler needs the same "no turn-bridge loop
/// owns this" evidence the release guard uses, but a session key carries a tmux
/// name rather than a Discord channel id, so presence is resolved by tmux name
/// there. `rebind_origin` rows are synthetic reattach markers, not a running
/// turn, and must not read as liveness.
///
/// #5464 T5 S6b — presence alone used to be the answer (`-> bool`). It is too
/// coarse for the reconciler's apply-time check: a candidate-time orphan record
/// and an apply-time live turn are both "present", so the two collapse into
/// "nothing changed" and the live row is idled anyway. `load_inflight_states`
/// already parses every state file before the presence filter runs, so
/// returning the claiming episode's identity costs no extra I/O and no extra
/// parse pass.
///
/// NOTE: the loader takes per-path locks to revalidate, backfills finalizer
/// ids on rows it keeps, and emits the one-to-one invariant event. It never
/// unlinks: a row its verdict would retire is hidden, so it reads `Unclaimed`
/// here until the boot reaper retires it. The reconciler reads that as
/// `Absent`, a named I20 violation until hidden rows report as unknown.
pub fn inflight_episode_lookup_for_tmux_name(
    provider: &ProviderKind,
    tmux_name: &str,
) -> InflightEpisodeLookup {
    let Some(root) = super::inflight::inflight_runtime_root() else {
        return InflightEpisodeLookup::Unprobeable;
    };
    // Keep the loader's backfill behaviour, but retain whether every
    // candidate row could be inspected. Only a missing provider directory is a
    // complete empty store; all other enumeration/read failures are unknown.
    let loaded = super::inflight::load_inflight_states_for_probe_from_root(&root, provider);
    if !loaded.complete {
        return InflightEpisodeLookup::Unprobeable;
    }
    let mut claims = loaded.states.into_iter().filter(|state| {
        !state.rebind_origin && state.tmux_session_name.as_deref() == Some(tmux_name)
    });
    let Some(claim) = claims.next() else {
        return InflightEpisodeLookup::Unclaimed;
    };
    if claims.next().is_some() {
        return InflightEpisodeLookup::Ambiguous;
    }
    InflightEpisodeLookup::Claimed(InflightEpisodeIdentity {
        started_at: claim.started_at,
        user_msg_id: claim.user_msg_id,
        turn_nonce: claim.turn_nonce,
        turn_start_offset: claim.turn_start_offset,
    })
}

pub fn collect_zombie_foreground_evidence(
    provider: &ProviderKind,
    channel_id: ChannelId,
    active_token: Option<&Arc<CancelToken>>,
) -> ZombieForegroundEvidence {
    let Some(token) = active_token else {
        return ZombieForegroundEvidence {
            mailbox_holds_active_turn: false,
            active_turn_cancelled: false,
            inflight_state_present: false,
            tui_structurally_idle: None,
        };
    };
    ZombieForegroundEvidence {
        mailbox_holds_active_turn: true,
        active_turn_cancelled: token.cancelled.load(std::sync::atomic::Ordering::Relaxed),
        inflight_state_present: super::inflight::inflight_state_file_exists(
            provider,
            channel_id.get(),
        ),
        tui_structurally_idle: tui_structurally_idle(provider, token),
    }
}

/// Terminal evidence and exact token identity must agree before releasing the anchor.
pub async fn release_zombie_foreground_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    surface: &str,
) -> ZombieForegroundReleaseOutcome {
    release_zombie_foreground_turn_guarded(shared, provider, channel_id, surface, |_| true).await
}

pub(in crate::services::discord) async fn release_zombie_foreground_turn_guarded(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    surface: &str,
    before_finish: impl Fn(&ChannelMailboxSnapshot) -> bool + Send,
) -> ZombieForegroundReleaseOutcome {
    release_with_evidence(
        shared,
        provider,
        channel_id,
        surface,
        |snapshot| {
            collect_zombie_foreground_evidence(provider, channel_id, snapshot.cancel_token.as_ref())
        },
        before_finish,
    )
    .await
}

pub(in crate::services::discord) fn cancelled_foreground(
    snapshot: &ChannelMailboxSnapshot,
) -> Option<&Arc<CancelToken>> {
    snapshot.cancel_token.as_ref().filter(|token| {
        !snapshot.active_turn_kind.is_background()
            && token.cancelled.load(std::sync::atomic::Ordering::Acquire)
    })
}

pub(in crate::services::discord) async fn release_cancelled_queue_anchor(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> bool {
    let Some(token) = cancelled_foreground(snapshot) else {
        return false;
    };
    if !super::idle_queue_snapshot_has_pending_or_marker_backlog(
        shared, provider, channel, snapshot,
    ) {
        return false;
    }
    let outcome = finish_cancelled_anchor(shared, provider, channel, token, snapshot).await;
    if awaiting_host_evidence(outcome) {
        watch_cancelled_host(shared, provider, channel, token);
    }
    outcome.released
}

fn awaiting_host_evidence(outcome: ZombieForegroundReleaseOutcome) -> bool {
    !outcome.released && matches!(outcome.verdict, Some(
        ZombieForegroundVerdict::HoldInflightPresent | ZombieForegroundVerdict::HoldTuiNotIdle
    ))
}

async fn finish_cancelled_anchor(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    token: &Arc<CancelToken>,
    snapshot: &ChannelMailboxSnapshot,
) -> ZombieForegroundReleaseOutcome {
    let permits = |observed: &ChannelMailboxSnapshot| {
        observed
            .cancel_token
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, token))
            && !shared
                .turn_finalizer
                .guarded_finish_residues()
                .get(&channel)
                .is_some_and(|residue| residue.matches_observed_owner(observed))
    };
    if !permits(snapshot) {
        return ZombieForegroundReleaseOutcome::default();
    }
    release_with_evidence(
        shared,
        provider,
        channel,
        "queued_cancelled_anchor",
        |observed| {
            collect_zombie_foreground_evidence(provider, channel, observed.cancel_token.as_ref())
        },
        |observed| {
            permits(observed)
                && !super::inflight::inflight_state_file_exists(provider, channel.get())
        },
    )
    .await
}

struct CancelledHostWatch(std::sync::Weak<SharedData>, (ChannelId, usize));

impl Drop for CancelledHostWatch {
    fn drop(&mut self) {
        if let Some(shared) = self.0.upgrade() {
            shared.restart.cancelled_host_witnesses.remove(&self.1);
        }
    }
}

fn watch_cancelled_host(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    token: &Arc<CancelToken>,
) {
    use notify::{EventKind, RecursiveMode, Watcher};
    let key = (channel, Arc::as_ptr(token) as usize);
    if !shared.restart.cancelled_host_witnesses.insert(key) {
        return;
    }
    let watch = CancelledHostWatch(Arc::downgrade(shared), key);
    let Some(root) = super::inflight::inflight_runtime_root() else {
        return;
    };
    let row = super::inflight::inflight_state_path(&root, provider, channel.get());
    let session = token.tmux_session_name();
    if session
        .as_ref()
        .is_some_and(|name| !super::host_liveness::local_tmux(name, None))
    {
        return;
    }
    let output = session
        .as_deref()
        .and_then(|name| crate::services::session_host::resolve_session_temp_path(name, "jsonl"))
        .map(std::path::PathBuf::from);
    let paths: Vec<_> = std::iter::once(row).chain(output).collect();
    let names: Vec<_> = paths.iter().filter_map(|p| p.file_name().map(ToOwned::to_owned)).collect();
    let changed = Arc::new(tokio::sync::Notify::new());
    let notice = changed.clone();
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if event.is_ok_and(|event| {
            !matches!(event.kind, EventKind::Access(_))
                && event.paths.iter().any(|path| path.file_name().is_some_and(|name| {
                    names.iter().any(|target| target.as_os_str() == name)
                }))
        }) {
            notice.notify_one();
        }
    }).ok();
    let watcher = watcher.and_then(|mut watcher| {
        let watching = paths.iter().filter_map(|p| p.parent())
            .map(|dir| watcher.watch(dir, RecursiveMode::NonRecursive))
            .fold(false, |attached, result| match result {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(channel_id = channel.get(), %error, "cancelled anchor host evidence watch unavailable");
                    attached
                }
            });
        watching.then_some(watcher)
    });
    let mut completion = super::turn_completion_events::subscribe_turn_completion_events(shared);
    let (provider, token) = (provider.clone(), token.clone());
    super::task_supervisor::spawn_observed("cancelled_anchor_host_evidence", async move {
        let watcher = watcher;
        loop {
            let verdict = {
                let Some(shared) = watch.0.upgrade() else {
                    break;
                };
                let snapshot = super::mailbox_snapshot(&shared, channel).await;
                if !super::idle_queue_snapshot_has_pending_or_marker_backlog(
                    &shared, &provider, channel, &snapshot,
                ) {
                    break;
                }
                let result =
                    finish_cancelled_anchor(&shared, &provider, channel, &token, &snapshot).await;
                if !awaiting_host_evidence(result) {
                    break;
                }
                result.verdict
            };
            let confirm_host =
                watcher.is_none() || verdict == Some(ZombieForegroundVerdict::HoldTuiNotIdle);
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                tokio::select! {
                    () = changed.notified() => break,
                    () = tokio::time::sleep_until(deadline), if confirm_host => break,
                    event = completion.recv() => match event {
                        Ok(event) if event.channel_id != channel => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        _ => break,
                    },
                }
            }
        }
    });
}

/// An unreadable store or a row that exists but cannot be parsed both keep the lease.
#[cfg(unix)]
fn inflight_confirmed_absent(provider: &ProviderKind, channel: ChannelId) -> bool {
    use std::io::ErrorKind;
    let Some(root) = super::inflight::inflight_runtime_root() else {
        return false;
    };
    let row = super::inflight::inflight_state_path(&root, provider, channel.get());
    // Check the containing directories too: a broken link can otherwise look like a missing row.
    root.parent()
        .is_some_and(|runtime| std::fs::metadata(runtime).is_ok_and(|meta| meta.is_dir()))
        && row
            .ancestors()
            .skip(1)
            .take(2)
            .all(|dir| match std::fs::symlink_metadata(dir) {
                Ok(meta) => meta.is_dir(),
                Err(error) => error.kind() == ErrorKind::NotFound,
            })
        && std::fs::symlink_metadata(row).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

#[cfg(unix)]
pub async fn release_cancelled_herdr_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    expected: &Arc<CancelToken>,
) {
    use std::sync::atomic::Ordering;
    if !inflight_confirmed_absent(provider, channel)
        || super::host_liveness::herdr_turn_end::confirmed(
            shared,
            provider,
            channel.get(),
            expected,
        )
        .await
        .is_none()
    {
        return;
    }
    release_with_evidence(
        shared,
        provider,
        channel,
        "/stop",
        |snapshot| ZombieForegroundEvidence {
            mailbox_holds_active_turn: snapshot
                .cancel_token
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, expected)),
            active_turn_cancelled: expected.cancelled.load(Ordering::Acquire),
            inflight_state_present: !inflight_confirmed_absent(provider, channel),
            tui_structurally_idle: Some(true),
        },
        |_| inflight_confirmed_absent(provider, channel),
    )
    .await;
}

async fn release_with_evidence(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    surface: &str,
    collect: impl FnOnce(&ChannelMailboxSnapshot) -> ZombieForegroundEvidence + Send,
    before_finish: impl Fn(&ChannelMailboxSnapshot) -> bool + Send,
) -> ZombieForegroundReleaseOutcome {
    let Some(handle) = shared.mailbox_peek(channel_id) else {
        return ZombieForegroundReleaseOutcome::default();
    };
    let snapshot = handle.snapshot().await;
    let evidence = collect(&snapshot);
    let verdict = classify_zombie_foreground(evidence);

    if !verdict.is_release() {
        tracing::debug!(
            provider = provider.as_str(),
            channel_id = channel_id.get(),
            surface,
            verdict = verdict.as_str(),
            mailbox_holds_active_turn = evidence.mailbox_holds_active_turn,
            active_turn_cancelled = evidence.active_turn_cancelled,
            inflight_state_present = evidence.inflight_state_present,
            tui_structurally_idle = ?evidence.tui_structurally_idle,
            "[zombie-foreground] mailbox foreground ownership held"
        );
        return ZombieForegroundReleaseOutcome {
            verdict: Some(verdict),
            released: false,
            queue_depth_after: snapshot.queue_depth(),
            queue_kickoff_scheduled: false,
        };
    }

    #[cfg(all(unix, any(test, feature = "test-support")))]
    cancel_backstop_test_support::pause_after_evidence(channel_id).await;
    if !before_finish(&snapshot) {
        tracing::debug!(
            channel_id = channel_id.get(),
            surface,
            "zombie release authority changed before finish"
        );
        return ZombieForegroundReleaseOutcome {
            verdict: Some(verdict),
            released: false,
            queue_depth_after: snapshot.queue_depth(),
            queue_kickoff_scheduled: false,
        };
    }
    let finish = super::mailbox_finish::mailbox_finish_judged_turn(
        shared,
        provider,
        channel_id,
        snapshot.cancel_token.as_ref(),
        super::mailbox_finish::MailboxLookup::Peek,
    )
    .await;
    #[cfg(all(unix, any(test, feature = "test-support")))]
    cancel_backstop_test_support::record_finish(channel_id, &finish);
    let finish_status = match &finish {
        crate::services::turn_orchestrator::TokenFinish::Finished(_) => "finished",
        crate::services::turn_orchestrator::TokenFinish::NoActiveTurn(_) => "no_active_turn",
        crate::services::turn_orchestrator::TokenFinish::TokenMismatch { .. } => "token_mismatch",
        crate::services::turn_orchestrator::TokenFinish::Unavailable => "unavailable",
        crate::services::turn_orchestrator::TokenFinish::NoMailbox => "no_mailbox",
    };
    let finished = match &finish {
        crate::services::turn_orchestrator::TokenFinish::Finished(result) => Some(result),
        _ => None,
    };
    let released = finished.is_some();
    if released {
        super::saturating_decrement_global_active(shared);
    }
    let queue_depth_after = handle.snapshot().await.queue_depth();

    // The queued user messages must not merely survive the release — the
    // channel is idle now, so nothing else will come along to promote them.
    let queue_kickoff_scheduled =
        finished.is_some_and(|result| result.mailbox_online && result.has_pending);
    if queue_kickoff_scheduled {
        super::schedule_deferred_idle_queue_kickoff_immediate(
            shared.clone(),
            provider.clone(),
            channel_id,
            "zombie_foreground_release",
        );
    }

    tracing::warn!(
        provider = provider.as_str(),
        channel_id = channel_id.get(),
        surface,
        verdict = verdict.as_str(),
        finish_status,
        released,
        queue_depth_after,
        queue_kickoff_scheduled,
        inflight_state_present = evidence.inflight_state_present,
        tui_structurally_idle = ?evidence.tui_structurally_idle,
        "[zombie-foreground] evaluated terminal evidence after cancellation"
    );

    ZombieForegroundReleaseOutcome {
        verdict: Some(verdict),
        released,
        queue_depth_after,
        queue_kickoff_scheduled,
    }
}

#[cfg(all(unix, any(test, feature = "test-support")))]
#[path = "zombie_foreground_release/cancel_backstop_test_support.rs"]
pub mod cancel_backstop_test_support;
#[cfg(all(test, unix))]
#[path = "zombie_foreground_release/cancel_backstop_tests.rs"]
mod cancel_backstop_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::host_liveness::readiness_is_structurally_idle;
    use crate::services::tmux_turn_liveness::IndependentTmuxReadiness;

    fn zombie() -> ZombieForegroundEvidence {
        ZombieForegroundEvidence {
            mailbox_holds_active_turn: true,
            active_turn_cancelled: true,
            inflight_state_present: false,
            tui_structurally_idle: Some(true),
        }
    }

    /// The exact production shape from #5176: `active_turn=foreground`,
    /// `mailbox_has_cancel_token=true`, `inflight_state_present=false`, TUI
    /// parked at the `❯` prompt. This is the configuration in which `/stop`
    /// reported `decision=skip_pre_generation` + `status="sent"` and changed
    /// nothing.
    #[test]
    fn issue_5176_zombie_shape_releases() {
        assert_eq!(
            classify_zombie_foreground(zombie()),
            ZombieForegroundVerdict::Release
        );
    }

    /// The counter-direction, which is the real risk of this fix. Each of the
    /// three gates must independently be able to save a live turn.
    #[test]
    fn live_turn_is_never_released_by_any_single_missing_evidence() {
        let inflight_running = ZombieForegroundEvidence {
            inflight_state_present: true,
            ..zombie()
        };
        assert_eq!(
            classify_zombie_foreground(inflight_running),
            ZombieForegroundVerdict::HoldInflightPresent,
            "a turn-bridge loop still owns this turn"
        );

        let streaming_pane = ZombieForegroundEvidence {
            tui_structurally_idle: Some(false),
            ..zombie()
        };
        assert_eq!(
            classify_zombie_foreground(streaming_pane),
            ZombieForegroundVerdict::HoldTuiNotIdle,
            "a streaming or unprobeable pane is not terminal evidence"
        );

        let not_cancelled = ZombieForegroundEvidence {
            active_turn_cancelled: false,
            ..zombie()
        };
        assert_eq!(
            classify_zombie_foreground(not_cancelled),
            ZombieForegroundVerdict::HoldTurnNotCancelled,
            "nobody asked this turn to stop"
        );

        // A turn that is running hard: every gate says live.
        let fully_live = ZombieForegroundEvidence {
            mailbox_holds_active_turn: true,
            active_turn_cancelled: false,
            inflight_state_present: true,
            tui_structurally_idle: Some(false),
        };
        assert!(!classify_zombie_foreground(fully_live).is_release());
    }

    #[test]
    fn idle_mailbox_is_a_hold_not_a_release() {
        let idle = ZombieForegroundEvidence {
            mailbox_holds_active_turn: false,
            active_turn_cancelled: false,
            inflight_state_present: false,
            tui_structurally_idle: Some(true),
        };
        assert_eq!(
            classify_zombie_foreground(idle),
            ZombieForegroundVerdict::HoldNoActiveTurn
        );
        assert_eq!(
            collect_zombie_foreground_evidence(&ProviderKind::Claude, ChannelId::new(1), None),
            ZombieForegroundEvidence {
                mailbox_holds_active_turn: false,
                active_turn_cancelled: false,
                inflight_state_present: false,
                tui_structurally_idle: None,
            }
        );
    }

    #[test]
    fn only_terminal_tmux_readiness_counts_as_structurally_idle() {
        assert!(readiness_is_structurally_idle(
            IndependentTmuxReadiness::Missing
        ));
        assert!(readiness_is_structurally_idle(
            IndependentTmuxReadiness::ReadyForInput
        ));
        assert!(
            !readiness_is_structurally_idle(IndependentTmuxReadiness::LiveOrAmbiguous),
            "probe failure and streaming panes must fail closed"
        );
    }

    mod fixtures {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use std::time::Instant;

        use poise::serenity_prelude::{ChannelId, MessageId, UserId};

        use crate::services::discord::inflight::InflightTurnState;
        use crate::services::provider::{CancelToken, ProviderKind};
        use crate::services::turn_orchestrator::{Intervention, InterventionMode};

        use super::super::{ZombieForegroundVerdict, release_zombie_foreground_turn};
        #[cfg(unix)]
        use crate::services::discord::turn_finalizer::test_support::missing_tmux_fixture;

        const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

        /// Isolate the runtime root (inflight records + pending-queue files) for
        /// one test. `TestEnvVarGuard` is the canonical serialization path here:
        /// it owns the shared test-env mutex for its whole lifetime, so the root
        /// stays set across the awaits without a bare lock guard on the stack.
        fn isolated_runtime_root(tmp: &tempfile::TempDir) -> crate::config::TestEnvVarGuard {
            crate::config::TestEnvVarGuard::set_path(AGENTDESK_ROOT_DIR_ENV, tmp.path())
        }

        fn queued_user_message(message_id: u64) -> Intervention {
            Intervention {
                author_id: UserId::new(1),
                author_is_bot: false,
                message_id: MessageId::new(message_id),
                queued_generation: crate::services::discord::runtime_store::process_generation(),
                source_message_ids: vec![MessageId::new(message_id)],
                source_message_queued_generations: Vec::new(),
                source_text_segments: Vec::new(),
                text: "the instruction that #5176 locked behind a zombie".to_string(),
                mode: InterventionMode::Soft,
                created_at: Instant::now(),
                reply_context: None,
                has_reply_boundary: false,
                merge_consecutive: false,
                pending_uploads: Vec::new(),
            }
        }

        fn inflight_row(channel_id: ChannelId) -> InflightTurnState {
            InflightTurnState::new(
                ProviderKind::Claude,
                channel_id.get(),
                Some("adk-cc".to_string()),
                7,
                700,
                701,
                "a genuinely running turn".to_string(),
                Some("session".to_string()),
                Some("AgentDesk-claude-5176-live".to_string()),
                Some("/tmp/claude-transcript.jsonl".to_string()),
                None,
                0,
            )
        }

        /// Anchor a foreground token with no inflight row and one queued message.
        /// Each caller supplies the session evidence it needs to exercise.
        async fn seed_zombie_channel(
            shared: &Arc<crate::services::discord::SharedData>,
            provider: &ProviderKind,
            channel_id: ChannelId,
            cancelled: bool,
        ) -> Arc<CancelToken> {
            let token = Arc::new(CancelToken::new());
            token.cancelled.store(cancelled, Ordering::Relaxed);
            assert!(
                shared
                    .mailbox(channel_id)
                    .try_start_turn(token.clone(), UserId::new(7), MessageId::new(70))
                    .await,
                "fixture must own the mailbox foreground slot"
            );
            shared
                .mailbox(channel_id)
                .replace_queue(
                    vec![queued_user_message(9_001)],
                    crate::services::discord::queue_persistence_context(
                        shared, provider, channel_id,
                    ),
                )
                .await;
            token
        }

        #[tokio::test]
        async fn unmeasured_session_keeps_foreground_until_a_later_idle_probe() {
            let tmp = tempfile::tempdir().unwrap();
            let _root = isolated_runtime_root(&tmp);
            #[cfg(unix)]
            let _tmux = missing_tmux_fixture(&tmp);
            let provider = ProviderKind::Claude;
            let mut wrongly_released = Vec::new();
            for (i, name) in [None, Some(""), Some(" \t\n")].into_iter().enumerate() {
                let channel_id = ChannelId::new(6_037_001 + i as u64);
                let shared = crate::services::discord::make_shared_data_for_tests();
                let token = seed_zombie_channel(&shared, &provider, channel_id, true).await;
                *token.tmux_binding.lock().unwrap() = name.map(|name| {
                    crate::services::provider::cancel_token_cleanup::authority::TmuxBinding::NameOnly {
                        name: name.to_string(),
                    }
                });
                let outcome = release_zombie_foreground_turn(
                    &shared,
                    &provider,
                    channel_id,
                    "test/unmeasured",
                )
                .await;
                if outcome.verdict != Some(ZombieForegroundVerdict::HoldTuiNotIdle) {
                    wrongly_released.push(name);
                    continue;
                }
                assert!(!outcome.released);
                assert!(!outcome.queue_kickoff_scheduled);
                let snapshot = shared.mailbox(channel_id).snapshot().await;
                assert!(
                    snapshot
                        .cancel_token
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &token))
                );
                assert_eq!(snapshot.intervention_queue.len(), 1);
                assert!(
                    !tmp.path().join("tmux.calls").exists(),
                    "an unbound token must not probe tmux"
                );
                #[cfg(unix)]
                {
                    token.bind_unmanaged_session_name(&format!("AgentDesk-claude-unmeasured-{i}"));
                    let outcome = release_zombie_foreground_turn(
                        &shared,
                        &provider,
                        channel_id,
                        "test/rebound",
                    )
                    .await;
                    assert!(
                        outcome.released,
                        "a measured missing pane remains terminal evidence"
                    );
                    assert!(outcome.queue_kickoff_scheduled);
                    assert!(
                        std::fs::read_to_string(tmp.path().join("tmux.calls"))
                            .unwrap()
                            .contains("has-session")
                    );
                    std::fs::remove_file(tmp.path().join("tmux.calls")).unwrap();
                }
            }
            assert!(
                wrongly_released.is_empty(),
                "unmeasured sessions released: {wrongly_released:?}"
            );
        }

        /// The zombie is actually released, AND the queued user message
        /// survives the release and gets a promotion scheduled. `/stop` and the
        /// cancel API both reach this code through
        /// `release_zombie_foreground_turn`, so pinning it here pins both.
        #[cfg(unix)]
        #[tokio::test]
        async fn zombie_foreground_turn_is_released_and_the_queue_survives() {
            let tmp = tempfile::tempdir().unwrap();
            let _root = isolated_runtime_root(&tmp);
            let _tmux = missing_tmux_fixture(&tmp);

            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(5_176_001);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let token = seed_zombie_channel(&shared, &provider, channel_id, true).await;
            token.bind_unmanaged_session_name("AgentDesk-claude-measured-zombie");

            let outcome =
                release_zombie_foreground_turn(&shared, &provider, channel_id, "test/stop").await;

            assert_eq!(outcome.verdict, Some(ZombieForegroundVerdict::Release));
            assert!(
                outcome.released,
                "cancel success means the mailbox let go of the foreground slot"
            );
            let snapshot = shared.mailbox(channel_id).snapshot().await;
            assert!(
                snapshot.cancel_token.is_none(),
                "mailbox must no longer anchor the zombie turn"
            );
            assert!(snapshot.active_user_message_id.is_none());
            assert_eq!(
                snapshot.intervention_queue.len(),
                1,
                "the queued user message must NOT be discarded by the release"
            );
            assert_eq!(outcome.queue_depth_after, 1);
            assert!(
                outcome.queue_kickoff_scheduled,
                "an idle mailbox with a backlog must arm a promotion, or the message stays parked"
            );
            drop(token);
        }

        /// The dangerous direction. A turn that nobody cancelled keeps its
        /// foreground slot even though the other two evidences look terminal.
        #[tokio::test]
        async fn uncancelled_live_turn_keeps_its_foreground_slot() {
            let tmp = tempfile::tempdir().unwrap();
            let _root = isolated_runtime_root(&tmp);
            #[cfg(unix)]
            let _tmux = missing_tmux_fixture(&tmp);

            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(5_176_002);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let token = seed_zombie_channel(&shared, &provider, channel_id, false).await;
            token.bind_unmanaged_session_name("AgentDesk-claude-measured-uncancelled");
            #[cfg(unix)]
            assert_eq!(
                super::super::tui_structurally_idle(&provider, &token),
                Some(true)
            );

            let outcome =
                release_zombie_foreground_turn(&shared, &provider, channel_id, "test/stop").await;

            assert_eq!(
                outcome.verdict,
                Some(ZombieForegroundVerdict::HoldTurnNotCancelled)
            );
            assert!(!outcome.released);
            let snapshot = shared.mailbox(channel_id).snapshot().await;
            assert!(
                snapshot
                    .cancel_token
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &token)),
                "a turn nobody asked to stop must survive the release probe"
            );
        }

        /// The other dangerous direction, and the one that matters most: a
        /// CANCELLED turn whose turn-bridge loop is still alive (inflight row
        /// present) must keep its foreground slot, because that loop will run
        /// the canonical exit itself. Releasing here would let a second turn
        /// start on top of a running one.
        #[tokio::test]
        async fn cancelled_turn_with_live_inflight_keeps_its_foreground_slot() {
            let tmp = tempfile::tempdir().unwrap();
            let _root = isolated_runtime_root(&tmp);
            #[cfg(unix)]
            let _tmux = missing_tmux_fixture(&tmp);

            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(5_176_003);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let token = seed_zombie_channel(&shared, &provider, channel_id, true).await;
            token.bind_unmanaged_session_name("AgentDesk-claude-measured-inflight");
            #[cfg(unix)]
            assert_eq!(
                super::super::tui_structurally_idle(&provider, &token),
                Some(true)
            );
            crate::services::discord::inflight::save_inflight_state(&inflight_row(channel_id))
                .expect("seed a live inflight turn row");

            let outcome =
                release_zombie_foreground_turn(&shared, &provider, channel_id, "test/stop").await;

            assert_eq!(
                outcome.verdict,
                Some(ZombieForegroundVerdict::HoldInflightPresent)
            );
            assert!(!outcome.released);
            assert!(
                shared
                    .mailbox(channel_id)
                    .snapshot()
                    .await
                    .cancel_token
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &token)),
                "a live turn-bridge loop owns the canonical exit; the release must not steal it"
            );
        }

        const CLAIMED_TMUX: &str = "AgentDesk-claude-5464-claimed";

        /// One persisted row claiming `CLAIMED_TMUX`, with every identity axis
        /// set to a distinguishable value so a witness can tell which field the
        /// extractor actually read.
        fn episode_row(
            channel_id: ChannelId,
            started_at: &str,
            user_msg_id: u64,
            turn_nonce: Option<&str>,
            turn_start_offset: Option<u64>,
        ) -> InflightTurnState {
            let mut state = inflight_row(channel_id);
            state.tmux_session_name = Some(CLAIMED_TMUX.to_string());
            state.started_at = started_at.to_string();
            state.user_msg_id = user_msg_id;
            state.turn_nonce = turn_nonce.map(str::to_string);
            state.turn_start_offset = turn_start_offset;
            state
        }

        fn persist(state: &InflightTurnState) {
            crate::services::discord::inflight::save_inflight_state(state)
                .expect("seed an inflight row");
        }

        fn lookup() -> super::super::InflightEpisodeLookup {
            super::super::inflight_episode_lookup_for_tmux_name(&ProviderKind::Claude, CLAIMED_TMUX)
        }

        /// The identity EXTRACTION axis of ERRATUM E1, driven through the real
        /// loader against a real on-disk row.
        ///
        /// The reconciler's transition witnesses inject `InflightObservation`
        /// values directly, so none of them executes this function. Without
        /// this test, rebuilding the identity out of progress fields — swapping
        /// `user_msg_id` for `current_msg_id`, or `turn_start_offset` for
        /// `last_offset` — would still compile and leave every one of those
        /// witnesses green, while at runtime every tick would report a fresh
        /// transition, hold forever, and starve recovery. That is precisely the
        /// harm E1-2 rejected mtime/size for.
        #[test]
        fn episode_identity_is_extracted_from_the_stable_fields_only() {
            let tmp = tempfile::tempdir().unwrap();
            let _root = isolated_runtime_root(&tmp);
            let channel_id = ChannelId::new(5_464_101);

            let mut state = episode_row(
                channel_id,
                "2026-08-24 12:00:00",
                700,
                Some("nonce-a"),
                Some(4096),
            );
            // Progress fields are given values that must NOT show up in the
            // identity; each is distinct from every identity value above.
            state.current_msg_id = 9_001;
            state.last_offset = 55_555;
            persist(&state);

            let super::super::InflightEpisodeLookup::Claimed(identity) = lookup() else {
                panic!("one persisted row claiming this tmux session must read as Claimed");
            };
            assert_eq!(
                identity,
                super::super::InflightEpisodeIdentity {
                    started_at: "2026-08-24 12:00:00".to_string(),
                    user_msg_id: 700,
                    turn_nonce: Some("nonce-a".to_string()),
                    turn_start_offset: Some(4096),
                },
                "identity must come from the stable fields, not from current_msg_id/last_offset"
            );

            // The real counter-direction for mtime/size: the same episode
            // persisted again with only progress advancing. The file's contents,
            // size and mtime all change; the identity must not.
            state.current_msg_id = 9_002;
            state.last_offset = 66_666;
            state.full_response = "streamed more assistant text".to_string();
            persist(&state);
            let super::super::InflightEpisodeLookup::Claimed(after_progress) = lookup() else {
                panic!("the same episode must still read as Claimed after a progress rewrite");
            };
            assert_eq!(
                after_progress, identity,
                "re-persisting the same episode is not a change of authority"
            );
        }

        /// The three non-`Claimed` answers, each of which the reconciler must
        /// NOT read as "no turn is running".
        #[test]
        fn unreadable_ambiguous_and_rebind_only_stores_are_not_reported_as_a_claim() {
            let tmp = tempfile::tempdir().unwrap();
            let _root = isolated_runtime_root(&tmp);

            assert_eq!(
                lookup(),
                super::super::InflightEpisodeLookup::Unclaimed,
                "an empty store is a readable absence"
            );

            // A synthetic reattach marker is not a running turn.
            let mut rebind = episode_row(
                ChannelId::new(5_464_102),
                "2026-08-24 12:00:01",
                701,
                None,
                None,
            );
            rebind.rebind_origin = true;
            persist(&rebind);
            assert_eq!(
                lookup(),
                super::super::InflightEpisodeLookup::Unclaimed,
                "a rebind_origin row must not read as liveness"
            );

            // Two rows claiming one tmux session: the loader's one-to-one
            // invariant is broken, so no single row is authoritative and a
            // directory scan's order must not get to decide.
            persist(&episode_row(
                ChannelId::new(5_464_103),
                "2026-08-24 12:00:02",
                702,
                Some("nonce-b"),
                Some(1),
            ));
            persist(&episode_row(
                ChannelId::new(5_464_104),
                "2026-08-24 12:00:03",
                703,
                Some("nonce-c"),
                Some(2),
            ));
            assert_eq!(
                lookup(),
                super::super::InflightEpisodeLookup::Ambiguous,
                "two claims on one tmux session cannot resolve to one identity"
            );
        }

        /// A store that cannot be listed is not an empty store. The loader
        /// turns both into an empty vector, so this has to be caught before it.
        #[test]
        fn an_unlistable_store_is_unprobeable_rather_than_unclaimed() {
            let tmp = tempfile::tempdir().unwrap();
            let _root = isolated_runtime_root(&tmp);

            let root = crate::services::discord::inflight::inflight_runtime_root()
                .expect("the isolated root resolves");
            std::fs::create_dir_all(&root).unwrap();
            // Occupy the provider path with a non-directory. A missing provider
            // directory is complete empty; this other `read_dir` failure is not.
            std::fs::write(root.join(ProviderKind::Claude.as_str()), b"not a directory").unwrap();

            assert_eq!(
                lookup(),
                super::super::InflightEpisodeLookup::Unprobeable,
                "a provider-directory read failure is not evidence of absence"
            );

            std::fs::remove_file(root.join(ProviderKind::Claude.as_str())).unwrap();
            std::fs::create_dir_all(root.join(ProviderKind::Claude.as_str()).join("77.json"))
                .unwrap();
            assert_eq!(
                lookup(),
                super::super::InflightEpisodeLookup::Unprobeable,
                "an unreadable candidate JSON row is not evidence of absence"
            );
        }
    }

    #[test]
    fn verdict_labels_are_stable_for_operator_logs() {
        assert_eq!(ZombieForegroundVerdict::Release.as_str(), "release");
        assert_eq!(
            ZombieForegroundVerdict::HoldInflightPresent.as_str(),
            "hold_inflight_present"
        );
        assert_eq!(
            ZombieForegroundReleaseOutcome::default().verdict_str(),
            "not_probed"
        );
    }
}
