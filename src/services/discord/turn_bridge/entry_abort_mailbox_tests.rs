use crate::services::agent_protocol::StreamMessage;
use crate::services::discord::gateway::TurnGateway;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::turn_bridge::bridge_entry_persist::entry_abort_mailbox_tests::seed_context;
use crate::services::discord::turn_bridge::{BridgeCompletionSignal, spawn_turn_bridge};
use crate::services::discord::{
    self,
    health::mailbox::{ResidualOccupancy, mailbox_agent_turn_status},
};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::Intervention;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::{Arc, mpsc};

#[tokio::test]
async fn headless_entry_abort_releases_mailbox_without_touching_durable_owner() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    for (waiter, successor, caller) in [
        (true, false, "headless"),
        (false, false, "headless"),
        (true, true, "headless"),
        (true, false, "tui"),
        (true, false, "recovery"),
    ] {
        run_abort_case(waiter, successor, caller).await;
    }
}

async fn run_abort_case(waiter: bool, successor: bool, caller: &str) {
    let shared = discord::make_shared_data_for_tests();
    let mut row = InflightTurnState::new(
        shared.provider.clone(),
        6_333_001,
        None,
        1,
        77_013,
        18,
        String::new(),
        None,
        None,
        None,
        None,
        0,
    );
    let channel = ChannelId::new(row.channel_id);
    let message = MessageId::new(row.user_msg_id);
    let cancel = Arc::new(CancelToken::new());
    row.turn_nonce = cancel.turn_nonce().map(str::to_owned);
    if caller == "recovery" {
        assert!(
            discord::queue_io::mailbox_recovery_kickoff(
                &shared,
                channel,
                cancel.clone(),
                UserId::new(1),
                Some(message)
            )
            .await
            .activated_turn()
        );
    } else {
        let kind = if caller == "tui" {
            crate::services::turn_orchestrator::ActiveTurnKind::Background
        } else {
            crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent
        };
        assert!(
            discord::mailbox_try_start_turn_kinded(
                &shared,
                channel,
                cancel.clone(),
                UserId::new(1),
                message,
                kind
            )
            .await
        );
        discord::increment_global_active(&shared, "test_bridge_admission");
    }
    let mut incumbent = row.clone();
    incumbent.user_msg_id += 1;
    incumbent.turn_nonce = Some("durable-incumbent".into());
    discord::inflight::save_inflight_state(&incumbent).unwrap();
    let path = discord::inflight::inflight_state_path(
        &discord::inflight::inflight_runtime_root().unwrap(),
        &shared.provider,
        channel.get(),
    );
    let before = std::fs::read(&path).unwrap();
    let mut bridge = seed_context("", row);
    bridge.provider = shared.provider.clone();
    bridge.is_external_input_tui_direct = caller == "tui";
    bridge.user_msg_id = Some(message);
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
    bridge.completion_tx = waiter.then_some(completion_tx);
    let (_tx, rx) = mpsc::channel();
    let replacement = Arc::new(CancelToken::from_persisted_turn_nonce(
        cancel.turn_nonce().map(str::to_owned),
    ));
    if successor {
        discord::mailbox_finish_turn(&shared, &shared.provider, channel).await;
        assert!(
            discord::mailbox_try_start_turn(
                &shared,
                channel,
                replacement.clone(),
                UserId::new(1),
                message
            )
            .await
        );
    }
    let mut signals = shared.inflight_signals.subscribe();
    spawn_turn_bridge(shared.clone(), cancel.clone(), rx, bridge);
    if waiter {
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(5), completion_rx)
                .await
                .unwrap()
                .unwrap(),
            BridgeCompletionSignal::EntryAborted
        );
    }
    if successor {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while Arc::strong_count(&cancel) > 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("aborted bridge task must finish");
        let snapshot = discord::mailbox_snapshot(&shared, channel).await;
        assert!(Arc::ptr_eq(
            snapshot.cancel_token.as_ref().unwrap(),
            &replacement
        ));
        assert!(
            !replacement
                .cancelled
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(std::fs::read(path).unwrap(), before);
        assert!(signals.try_recv().is_err());
        return;
    }
    // The bridge reports abort before its asynchronous mailbox unwind finishes.
    let idle = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let snapshot = discord::mailbox_snapshot(&shared, channel).await;
            if snapshot.cancel_token.is_none()
                && cancel.cancelled.load(std::sync::atomic::Ordering::Relaxed)
                && shared
                    .restart
                    .global_active
                    .load(std::sync::atomic::Ordering::Relaxed)
                    == 0
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        idle.is_ok(),
        "EntryAborted must release the headless mailbox cancel token"
    );
    assert!(cancel.cancelled.load(std::sync::atomic::Ordering::Relaxed));
    assert!(signals.try_recv().is_err());
    let snapshot = discord::mailbox_snapshot(&shared, channel).await;
    if caller == "tui" {
        let readopted = discord::queue_io::mailbox_try_start_turn_adopting(
            &shared,
            channel,
            replacement,
            UserId::new(1),
            message,
            crate::services::turn_orchestrator::ActiveTurnKind::Background,
            cancel.turn_nonce().map(str::to_owned),
        )
        .await;
        assert!(!readopted.started && readopted.refused_released_episode);
    }
    assert_eq!(
        mailbox_agent_turn_status(snapshot.cancel_token.is_some(), ResidualOccupancy::None),
        "idle"
    );
    assert_eq!(
        shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        std::fs::read(path).unwrap(),
        before,
        "the durable incumbent must survive byte-for-byte"
    );
}

use crate::services::discord::formatting::ReplaceLongMessageOutcome;
use crate::services::discord::gateway::GatewayFuture;

impl TurnGateway for NoticeGateway {
    fn send_message<'a>(
        &'a self,
        _: ChannelId,
        _: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, String>> {
        self.sends.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.started.notify_one();
        if self.pending {
            Box::pin(std::future::pending())
        } else {
            Box::pin(async { Err("notice gateway down".to_string()) })
        }
    }
    fn edit_message<'a>(
        &'a self,
        _: ChannelId,
        _: MessageId,
        _: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn replace_message_with_outcome<'a>(
        &'a self,
        _: ChannelId,
        _: MessageId,
        _: &'a str,
    ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
        Box::pin(async { Ok(ReplaceLongMessageOutcome::EditedOriginal) })
    }
    fn schedule_retry_with_history<'a>(
        &'a self,
        _: ChannelId,
        _: MessageId,
        _: &'a str,
    ) -> GatewayFuture<'a, ()> {
        Box::pin(async {})
    }
    fn dispatch_queued_turn<'a>(
        &'a self,
        _: ChannelId,
        _: &'a Intervention,
        _: &'a str,
        _: bool,
        _: Option<Arc<crate::services::turn_orchestrator::DispatchLease>>,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn validate_live_routing<'a>(&'a self, _: ChannelId) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn requester_mention(&self) -> Option<String> {
        None
    }
    fn can_chain_locally(&self) -> bool {
        false
    }
    fn can_deliver_directly(&self) -> bool {
        true
    }
    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        Some(ProviderKind::Codex)
    }
}

/// A Herdr turn that took a user stop and ends without its provider's terminal keeps its mailbox
/// slot, token and row; the same turn without the stop finalizes and releases the slot.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn herdr_stopped_turn_without_provider_terminal_stays_held() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let held = herdr_stop_case(5_340_330_001, true).await;
    assert_eq!(held, (BridgeCompletionSignal::Unresolved, true, true));
    let released = herdr_stop_case(5_340_330_002, false).await;
    assert!(
        !released.1,
        "without a stop the turn frees its slot: {released:?}"
    );
}

/// (completion signal, mailbox still holds the token, inflight row present)
#[cfg(unix)]
async fn herdr_stop_case(channel_id: u64, stopped: bool) -> (BridgeCompletionSignal, bool, bool) {
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    let shared = discord::make_shared_data_for_tests();
    let mut row = InflightTurnState::new(
        ProviderKind::Codex,
        channel_id,
        None,
        1,
        77_100,
        18,
        String::new(),
        None,
        None,
        None,
        None,
        0,
    );
    let channel = ChannelId::new(channel_id);
    let message = MessageId::new(row.user_msg_id);
    let cancel = Arc::new(CancelToken::new());
    row.turn_nonce = cancel.turn_nonce().map(str::to_owned);
    let owner = HostedOwner {
        provider: "codex".into(),
        discord_token_hash: shared.token_hash.clone(),
        channel_id: channel_id.to_string(),
        logical_key: format!("AgentDesk-codex-held-{channel_id}"),
        owner_node: "node".into(),
        runtime_root: "/tmp".into(),
    };
    let intent = cancel.prepare_herdr_interrupt(ProviderKind::Codex, &owner);
    intent
        .user_stop
        .store(stopped, std::sync::atomic::Ordering::SeqCst);
    assert!(
        discord::mailbox_try_start_turn(&shared, channel, cancel.clone(), UserId::new(1), message)
            .await
    );
    discord::increment_global_active(&shared, "test_bridge_admission");
    discord::inflight::save_inflight_state(&row).unwrap();
    let mut bridge = seed_context("", row);
    bridge.provider = ProviderKind::Codex;
    bridge.user_msg_id = Some(message);
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
    bridge.completion_tx = Some(completion_tx);
    let (tx, rx) = mpsc::channel();
    tx.send(StreamMessage::Text {
        content: "partial".into(),
    })
    .unwrap();
    tx.send(StreamMessage::Done {
        result: "partial".into(),
        session_id: None,
    })
    .unwrap();
    drop(tx);
    spawn_turn_bridge(shared.clone(), cancel.clone(), rx, bridge);
    let signal = tokio::time::timeout(std::time::Duration::from_secs(20), completion_rx)
        .await
        .expect("the bridge reports")
        .unwrap();
    let settle = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut holds = true;
    while std::time::Instant::now() < settle {
        let snapshot = discord::mailbox_snapshot(&shared, channel).await;
        holds = snapshot
            .cancel_token
            .as_ref()
            .is_some_and(|token| Arc::ptr_eq(token, &cancel));
        if !stopped && !holds {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!cancel.cancelled.load(std::sync::atomic::Ordering::SeqCst) || !stopped);
    let row = discord::inflight::load_inflight_state(&ProviderKind::Codex, channel_id);
    (signal, holds, row.is_some())
}

/// A Herdr Codex turn from the real rollout reader through admission, the bridge and the finalizer.
#[cfg(unix)]
mod herdr_settlement {
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::discord::formatting::ReplaceLongMessageOutcome;
    use crate::services::discord::gateway::{GatewayFuture, TurnGateway};
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::discord::turn_bridge::{BridgeCompletionSignal, TurnBridgeContext};
    use crate::services::discord::{self, Intervention};
    use crate::services::provider::cancel_token_claude_interrupt::{
        HerdrSubmission, HerdrTurnStart,
    };
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::tui_prompt_dedupe::binding_events as events;
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, Mutex};

    impl TurnGateway for Recorder {
        fn send_message<'a>(
            &'a self,
            _: ChannelId,
            content: &'a str,
        ) -> GatewayFuture<'a, Result<MessageId, String>> {
            self.bodies.lock().unwrap().push(content.to_owned());
            Box::pin(async { Ok(MessageId::new(5_340_900)) })
        }
        fn edit_message<'a>(
            &'a self,
            _: ChannelId,
            _: MessageId,
            content: &'a str,
        ) -> GatewayFuture<'a, Result<(), String>> {
            self.bodies.lock().unwrap().push(content.to_owned());
            Box::pin(async { Ok(()) })
        }
        fn replace_message_with_outcome<'a>(
            &'a self,
            _: ChannelId,
            _: MessageId,
            content: &'a str,
        ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
            self.bodies.lock().unwrap().push(content.to_owned());
            Box::pin(async { Ok(ReplaceLongMessageOutcome::EditedOriginal) })
        }
        fn schedule_retry_with_history<'a>(
            &'a self,
            _: ChannelId,
            _: MessageId,
            _: &'a str,
        ) -> GatewayFuture<'a, ()> {
            *self.retries.lock().unwrap() += 1;
            Box::pin(async {})
        }
        fn dispatch_queued_turn<'a>(
            &'a self,
            _: ChannelId,
            _: &'a Intervention,
            _: &'a str,
            _: bool,
            _: Option<Arc<crate::services::turn_orchestrator::DispatchLease>>,
        ) -> GatewayFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn validate_live_routing<'a>(
            &'a self,
            _: ChannelId,
        ) -> GatewayFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn requester_mention(&self) -> Option<String> {
            None
        }
        fn can_chain_locally(&self) -> bool {
            false
        }
        fn can_deliver_directly(&self) -> bool {
            true
        }
        fn bot_owner_provider(&self) -> Option<ProviderKind> {
            Some(ProviderKind::Codex)
        }
    }
}
