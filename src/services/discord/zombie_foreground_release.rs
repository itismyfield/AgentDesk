use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;

pub(in crate::services::discord) use super::host_liveness::terminal_evidence_allows_mailbox_release;
pub use super::host_liveness::tui_structurally_idle;

use super::SharedData;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ZombieForegroundEvidence {
    pub mailbox_holds_active_turn: bool,
    pub active_turn_cancelled: bool,
    pub bridge_live: bool,
    pub tui_structurally_idle: Option<bool>,
}

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum ZombieForegroundVerdict {
        Release => "release",
        HoldNoActiveTurn => "hold_no_active_turn",
        HoldTurnNotCancelled => "hold_turn_not_cancelled",
        HoldLiveBridge => "hold_live_bridge",
        HoldTuiNotIdle => "hold_tui_not_idle",
    }
    pub const fn as_str(self) -> &'static str
);

impl ZombieForegroundVerdict {
    pub const fn is_release(self) -> bool {
        matches!(self, Self::Release)
    }
}

pub(in crate::services::discord) fn classify_zombie_foreground(
    evidence: ZombieForegroundEvidence,
) -> ZombieForegroundVerdict {
    if terminal_evidence_allows_mailbox_release(
        evidence.mailbox_holds_active_turn,
        evidence.active_turn_cancelled,
        evidence.bridge_live,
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
    if evidence.bridge_live {
        return ZombieForegroundVerdict::HoldLiveBridge;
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ZombieForegroundReleaseOutcome {
    pub verdict: Option<ZombieForegroundVerdict>,
    pub released: bool,
    pub queue_depth_after: usize,
    pub queue_kickoff_scheduled: bool,
}

impl ZombieForegroundReleaseOutcome {
    pub fn verdict_str(&self) -> &'static str {
        self.verdict
            .map_or("not_probed", ZombieForegroundVerdict::as_str)
    }
}

pub fn collect_zombie_foreground_evidence(
    provider: &ProviderKind,
    active_token: Option<&Arc<CancelToken>>,
) -> ZombieForegroundEvidence {
    let Some(token) = active_token else {
        return ZombieForegroundEvidence {
            mailbox_holds_active_turn: false,
            active_turn_cancelled: false,
            bridge_live: false,
            tui_structurally_idle: None,
        };
    };
    ZombieForegroundEvidence {
        mailbox_holds_active_turn: true,
        active_turn_cancelled: token.cancelled.load(std::sync::atomic::Ordering::Relaxed),
        bridge_live: token.native_stop.has_live_bridge(),
        tui_structurally_idle: tui_structurally_idle(provider, token),
    }
}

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
        |snapshot| collect_zombie_foreground_evidence(provider, snapshot.cancel_token.as_ref()),
        before_finish,
    )
    .await
}

pub struct CancelledBridgeRelease {
    guard: Option<Arc<()>>,
    owner: std::sync::Weak<SharedData>,
    token: std::sync::Weak<CancelToken>,
    provider: ProviderKind,
    channel: ChannelId,
}

impl CancelledBridgeRelease {
    pub fn register(
        shared: &Arc<SharedData>,
        token: &Arc<CancelToken>,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> Self {
        Self {
            guard: Some(token.native_stop.register_bridge()),
            owner: Arc::downgrade(shared),
            token: Arc::downgrade(token),
            provider: provider.clone(),
            channel,
        }
    }
}

impl Drop for CancelledBridgeRelease {
    fn drop(&mut self) {
        drop(self.guard.take());
        let (Some(shared), Some(token)) = (self.owner.upgrade(), self.token.upgrade()) else {
            return;
        };
        if token.cancelled.load(std::sync::atomic::Ordering::Acquire)
            && !token.is_completion_cleanup()
            && !token.native_stop.has_live_bridge()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let (provider, channel) = (self.provider.clone(), self.channel);
            let _runtime = runtime.enter();
            super::task_supervisor::spawn_observed("cancelled_bridge_released", async move {
                release_cancelled_after_source(&shared, &provider, channel, &token).await;
            });
        }
    }
}

fn residue_owns_anchor(
    shared: &SharedData,
    channel: ChannelId,
    observed: &ChannelMailboxSnapshot,
) -> bool {
    shared
        .turn_finalizer
        .guarded_finish_residues()
        .get(&channel)
        .is_some_and(|residue| residue.matches_observed_owner(observed))
}

async fn release_cancelled_after_source(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    expected: &Arc<CancelToken>,
) {
    let Some(mailbox) = shared.mailbox_peek(channel) else {
        return;
    };
    let observed = mailbox.snapshot().await;
    let same_owner = |observed: &ChannelMailboxSnapshot| {
        !observed.active_turn_kind.is_background()
            && observed
                .cancel_token
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, expected))
            && !residue_owns_anchor(shared, channel, observed)
    };
    if !same_owner(&observed)
        || !expected
            .cancelled
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return;
    }
    #[cfg(unix)]
    if expected.herdr_interrupt_state().is_some() {
        release_cancelled_herdr_turn(shared, provider, channel, expected).await;
        return;
    }
    release_zombie_foreground_turn_guarded(
        shared,
        provider,
        channel,
        "cancelled_source_release",
        same_owner,
    )
    .await;
}

#[cfg(unix)]
pub async fn watch_cancelled_herdr_release(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    expected: &Arc<CancelToken>,
) {
    if !expected
        .cancelled
        .load(std::sync::atomic::Ordering::Acquire)
        || expected.herdr_interrupt_state().is_none()
    {
        return;
    }
    if let Some(nonce) = expected.turn_nonce()
        && let Ok(Some(watch)) = super::inflight::row_removed::watch(provider, channel.get())
        && watch.key()["nonce"].as_str() == Some(nonce)
    {
        let (owner, token, provider) = (
            Arc::downgrade(shared),
            Arc::downgrade(expected),
            provider.clone(),
        );
        super::task_supervisor::spawn_observed("cancelled_inflight_removed", async move {
            watch.removed().await;
            if let (Some(shared), Some(token)) = (owner.upgrade(), token.upgrade()) {
                release_cancelled_after_source(&shared, &provider, channel, &token).await;
            }
        });
    }
    release_cancelled_after_source(shared, provider, channel, expected).await;
}

pub async fn release_cancelled_after_turn_signal(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) {
    if let Some(mailbox) = shared.mailbox_peek(channel)
        && let Some(token) = mailbox.snapshot().await.cancel_token
        && token.cancelled.load(std::sync::atomic::Ordering::Acquire)
    {
        release_cancelled_after_source(shared, provider, channel, &token).await;
    }
}

#[cfg(unix)]
pub async fn release_cancelled_herdr_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    expected: &Arc<CancelToken>,
) {
    use std::sync::atomic::Ordering;
    if super::host_liveness::herdr_turn_end::confirmed(shared, provider, channel.get(), expected)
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
            bridge_live: expected.native_stop.has_live_bridge(),
            tui_structurally_idle: Some(true),
        },
        |observed| {
            !expected.native_stop.has_live_bridge()
                && !residue_owns_anchor(shared, channel, observed)
        },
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
            bridge_live = evidence.bridge_live,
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
    let finish = super::mailbox_finish::mailbox_finish_stopped_turn(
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
        bridge_live = evidence.bridge_live,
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
            bridge_live: false,
            tui_structurally_idle: Some(true),
        }
    }

    #[test]
    fn issue_5176_zombie_shape_releases() {
        assert_eq!(
            classify_zombie_foreground(zombie()),
            ZombieForegroundVerdict::Release
        );
    }

    #[test]
    fn live_turn_is_never_released_by_any_single_missing_evidence() {
        let bridge_running = ZombieForegroundEvidence {
            bridge_live: true,
            ..zombie()
        };
        assert_eq!(
            classify_zombie_foreground(bridge_running),
            ZombieForegroundVerdict::HoldLiveBridge,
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
            bridge_live: true,
            tui_structurally_idle: Some(false),
        };
        assert!(!classify_zombie_foreground(fully_live).is_release());
    }

    #[test]
    fn idle_mailbox_is_a_hold_not_a_release() {
        let idle = ZombieForegroundEvidence {
            mailbox_holds_active_turn: false,
            active_turn_cancelled: false,
            bridge_live: false,
            tui_structurally_idle: Some(true),
        };
        assert_eq!(
            classify_zombie_foreground(idle),
            ZombieForegroundVerdict::HoldNoActiveTurn
        );
        assert_eq!(
            collect_zombie_foreground_evidence(&ProviderKind::Claude, None),
            ZombieForegroundEvidence {
                mailbox_holds_active_turn: false,
                active_turn_cancelled: false,
                bridge_live: false,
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

        use crate::services::provider::{CancelToken, ProviderKind};
        use crate::services::turn_orchestrator::{Intervention, InterventionMode};

        use super::super::{ZombieForegroundVerdict, release_zombie_foreground_turn};
        #[cfg(unix)]
        use crate::services::discord::turn_finalizer::test_support::missing_tmux_fixture;

        const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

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

        #[tokio::test]
        async fn cancelled_turn_with_live_bridge_keeps_its_foreground_slot() {
            let tmp = tempfile::tempdir().unwrap();
            let _root = isolated_runtime_root(&tmp);
            #[cfg(unix)]
            let _tmux = missing_tmux_fixture(&tmp);

            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(5_176_003);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let token = seed_zombie_channel(&shared, &provider, channel_id, true).await;
            token.bind_unmanaged_session_name("AgentDesk-claude-measured-bridge");
            #[cfg(unix)]
            assert_eq!(
                super::super::tui_structurally_idle(&provider, &token),
                Some(true)
            );
            let _bridge = token.native_stop.register_bridge();

            let outcome =
                release_zombie_foreground_turn(&shared, &provider, channel_id, "test/stop").await;

            assert_eq!(
                outcome.verdict,
                Some(ZombieForegroundVerdict::HoldLiveBridge)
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
    }

    #[test]
    fn verdict_labels_are_stable_for_operator_logs() {
        assert_eq!(ZombieForegroundVerdict::Release.as_str(), "release");
        assert_eq!(
            ZombieForegroundVerdict::HoldLiveBridge.as_str(),
            "hold_live_bridge"
        );
        assert_eq!(
            ZombieForegroundReleaseOutcome::default().verdict_str(),
            "not_probed"
        );
    }
}
