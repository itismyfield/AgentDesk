use super::*;
use crate::services::agent_protocol::StreamMessage;
use crate::services::discord::formatting::{self, ReplaceLongMessageOutcome};
use crate::services::discord::gateway::GatewayFuture;
use crate::services::discord::turn_bridge::bridge_entry_persist::entry_abort_mailbox_tests::seed_context;
use crate::services::discord::turn_bridge::single_message_footer::SEPARATE_PANEL_FOR_TESTS;
use crate::services::discord::{inflight, status_panel_singleton_store};
use crate::test_support::wait::{WAIT_CAP, await_within};
use poise::serenity_prelude::UserId;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Gateway {
    sent: Mutex<Vec<String>>,
    edits: Mutex<Vec<(MessageId, String)>>,
    missing: bool,
}

impl TurnGateway for Gateway {
    fn send_message<'a>(
        &'a self,
        _: ChannelId,
        text: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, String>> {
        self.sent.lock().unwrap().push(text.into());
        Box::pin(async { Ok(MessageId::new(900)) })
    }
    fn edit_message<'a>(
        &'a self,
        _: ChannelId,
        id: MessageId,
        text: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>> {
        self.edits.lock().unwrap().push((id, text.into()));
        Box::pin(async move {
            if self.missing {
                Err("404 Unknown Message".into())
            } else {
                Ok(())
            }
        })
    }
    fn replace_message_with_outcome<'a>(
        &'a self,
        channel: ChannelId,
        id: MessageId,
        text: &'a str,
    ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
        Box::pin(async move {
            self.edit_message(channel, id, text).await?;
            Ok(ReplaceLongMessageOutcome::EditedOriginal)
        })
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
        _: &'a crate::services::discord::Intervention,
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
        true
    }
    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        Some(ProviderKind::Claude)
    }
}

fn shared() -> Arc<SharedData> {
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared
}

fn state(channel: u64) -> InflightTurnState {
    InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        1,
        41,
        42,
        "turn".into(),
        None,
        None,
        None,
        None,
        0,
    )
}

#[tokio::test(flavor = "current_thread")]
async fn retired_bridge_creates_no_panel_in_either_layout() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let body = "The answer stays on its original message.";
    for (index, (two_message, separate_panel_mode)) in
        [(false, false), (true, false), (false, true), (true, true)]
            .into_iter()
            .enumerate()
    {
        let prior_mode = SEPARATE_PANEL_FOR_TESTS.replace(separate_panel_mode);
        let mut shared = shared();
        Arc::get_mut(&mut shared)
            .unwrap()
            .ui
            .two_message_panel_enabled = two_message;
        let gateway = Arc::new(Gateway::default());
        let cancel = Arc::new(crate::services::provider::CancelToken::new());
        let mut row = state(8_071_810 + index as u64);
        row.turn_nonce = cancel.turn_nonce().map(str::to_owned);
        let channel = ChannelId::new(row.channel_id);
        let answer = MessageId::new(row.current_msg_id);
        let user_msg = MessageId::new(row.user_msg_id);
        assert!(
            crate::services::discord::mailbox_try_start_turn(
                &shared,
                channel,
                cancel.clone(),
                UserId::new(1),
                user_msg,
            )
            .await
        );
        crate::services::discord::increment_global_active(&shared, "footer_retirement_test");
        inflight::save_inflight_state(&row).unwrap();
        let mut bridge = seed_context("", row);
        bridge.provider = ProviderKind::Claude;
        bridge.gateway = gateway.clone();
        bridge.user_msg_id = Some(user_msg);
        bridge.current_msg_id = Some(answer);
        let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
        bridge.completion_tx = Some(completion_tx);
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(StreamMessage::Text {
            content: body.into(),
        })
        .unwrap();
        tx.send(StreamMessage::Done {
            result: body.into(),
            session_id: None,
        })
        .unwrap();
        drop(tx);
        super::super::spawn_turn_bridge(shared, cancel, rx, bridge);
        let completion = await_within(completion_rx, WAIT_CAP).await.unwrap();
        SEPARATE_PANEL_FOR_TESTS.set(prior_mode);
        assert_eq!(completion, super::super::BridgeCompletionSignal::Finalized,);
        let posts = gateway.sent.lock().unwrap();
        assert!(
            matches!(posts.as_slice(), [summary] if summary.starts_with("-# ⏱️")),
            "expected only the completion summary, two_message={two_message}, \
             separate_panel_mode={separate_panel_mode}, posts={posts:?}"
        );
        let edits = gateway.edits.lock().unwrap();
        assert!(
            edits
                .iter()
                .any(|(id, text)| *id == answer && text.contains(body))
        );
        assert!(edits.iter().all(|(id, _)| *id == answer));
    }
}

#[tokio::test]
async fn retired_completion_without_panel_or_after_404_never_posts_fallback() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    for panel in [None, Some(MessageId::new(43))] {
        let gateway = Gateway {
            missing: true,
            ..Default::default()
        };
        let mut last = String::new();
        assert!(
            complete_status_panel_v2(
                &shared(),
                &gateway,
                ChannelId::new(8_071_811),
                panel,
                &ProviderKind::Claude,
                1_700_000_000,
                &mut last,
                false,
                false,
                "retirement_test",
                41,
                true,
                false
            )
            .await
        );
        assert!(gateway.sent.lock().unwrap().is_empty());
        let edits = gateway.edits.lock().unwrap();
        assert!(edits.iter().map(|(id, _)| *id).eq(panel));
        assert!(last.is_empty(), "an absent panel is not falsely committed");
    }
}

#[tokio::test]
async fn retired_upgrade_panels_complete_by_edit_for_success_and_failure() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let provider = ProviderKind::Claude;
    for failure in [false, true] {
        let channel = ChannelId::new(8_071_812 + u64::from(failure));
        let panel = MessageId::new(43);
        let row = state(channel.get());
        inflight::save_inflight_state(&row).unwrap();
        assert!(
            inflight::bind_status_panel(
                &provider,
                channel.get(),
                panel.get(),
                &inflight::StatusPanelBindGuard {
                    require_user_msg_id: Some(row.user_msg_id),
                    bump_status_panel_generation: true,
                    ..Default::default()
                },
            )
            .is_bound()
        );
        let mut restarted = shared();
        Arc::get_mut(&mut restarted)
            .unwrap()
            .ui
            .two_message_panel_enabled = true;
        let token_hash = &restarted.token_hash;
        let binding = status_panel_singleton_store::bind_if_owned(
            &provider,
            token_hash,
            channel.get(),
            panel.get(),
            None,
        )
        .unwrap();
        assert_eq!(
            crate::services::discord::footer_retirement::enqueue_completed_singletons(
                &provider, token_hash,
            ),
            0
        );
        let mut restored = inflight::load_inflight_state(&provider, channel.get()).unwrap();
        assert_eq!(
            status_panel_singleton_store::load(&provider, token_hash, channel.get()),
            Some(binding)
        );
        let restored_panel = status_panel_message_id_for_turn(&mut restored, true);
        assert_eq!(restored_panel, Some(panel));
        assert_eq!(restored.status_panel_generation, binding.generation);
        let gateway = Gateway::default();
        let mut last = String::new();
        assert!(
            complete_status_panel_v2(
                &restarted,
                &gateway,
                channel,
                restored_panel,
                &provider,
                1_700_000_000,
                &mut last,
                false,
                false,
                "retirement_upgrade",
                restored.user_msg_id,
                true,
                failure
            )
            .await
        );
        let edits = gateway.edits.lock().unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].0, panel);
        assert!(edits[0].1.contains(if failure {
            "⚠️ 실패"
        } else {
            "✅ 완료"
        }));
        assert_eq!(last, edits[0].1);
        assert!(gateway.sent.lock().unwrap().is_empty());
    }
    let gateway = Gateway::default();
    assert!(
        complete_status_panel_v2(
            &shared(),
            &gateway,
            ChannelId::new(8_071_814),
            None,
            &ProviderKind::Claude,
            0,
            &mut String::new(),
            false,
            false,
            "retirement_failure",
            41,
            true,
            true
        )
        .await
    );
    assert!(gateway.sent.lock().unwrap().is_empty() && gateway.edits.lock().unwrap().is_empty());
}

#[test]
fn retired_bridge_builder_preserves_actual_footer_budget_input() {
    use crate::services::discord::placeholder_live_events::footer_activity_tests::{
        START, six_tool_fixture,
    };
    let channel = ChannelId::new(8_071_815);
    let shared = six_tool_fixture(crate::config::ToolActivityDisplay::Summary, channel);
    assert!(
        crate::services::discord::single_message_panel_enabled(),
        "fixture exercises default-on footer host"
    );
    for unit in ["x", "한", "```rust\nlet x = 1;\n```\n\n"] {
        for len in [0, 1, 100, 1700, 3000, 6000] {
            let body = unit.repeat(len);
            let builder = || {
                super::super::single_message_footer::build_bridge_single_message_panel_status_block(
                    &shared,
                    channel,
                    &ProviderKind::Claude,
                    START,
                    "⠸",
                    &body,
                )
            };
            let block = builder();
            assert_eq!(
                block,
                shared
                    .ui
                    .placeholder_live_events
                    .render_footer_status_panel(
                        channel,
                        &ProviderKind::Claude,
                        START,
                        (&body, "⠸")
                    ),
                "budget input must retain the legacy panel, not a spinner"
            );
            assert!(block.len() > formatting::build_processing_status_block("⠸").len());
            if body.len() <= 100 {
                assert!(block.contains("fixture0"));
            }
            let text = formatting::build_status_panel_streaming_edit_text(
                &body,
                &block,
                &ProviderKind::Claude,
            );
            if body.is_empty() {
                assert_eq!(text, "⠋ 계속 처리 중");
            } else {
                assert!(!text.ends_with(&format!("\n\n{block}")));
                assert!(!text.contains("fixture0"));
            }
        }
    }
}
