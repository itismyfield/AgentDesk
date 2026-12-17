use crate::services::agent_protocol::StreamMessage;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::turn_bridge::bridge_entry_persist::entry_abort_mailbox_tests::seed_context;
use crate::services::discord::turn_bridge::spawn_turn_bridge;
use crate::services::discord::turn_context::BridgeCompletionSignal;
use crate::services::discord::{self};
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::{Arc, mpsc};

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
