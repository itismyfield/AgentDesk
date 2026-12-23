use super::*;
use crate::services::tui_o::turn_mode::TestConfirmation;
use crate::services::tui_prompt_dedupe::ObservedTuiPrompt;

fn run(body: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(body);
}

#[test]
fn n1a_confirmed_direct_prompt_posts_only_its_notice() {
    run(async {
        let h = RelayE2eHarness::start_with_health_registry().await;
        h.cache_relay_transport();
        h.answer_placeholders_immediately();
        h.use_mock_provider_bot(Duration::from_secs(5)).await;
        let tmux = "n1a-confirmed-direct-prompt";
        let _confirmed = TestConfirmation::new(CHANNEL_ID);
        let existing_request = 6_325_901;
        h.shared.ui.placeholder_live_events.set_turn_request_anchor(
            h.channel_id,
            Some(existing_request),
            None,
        );
        let prompt = ObservedTuiPrompt {
            hosted_source: None,
            provider: PROVIDER_KEY.into(),
            tmux_session_name: tmux.into(),
            prompt: "N1a direct prompt remains visible".into(),
            source_event_id: None,
            observed_at: chrono::Utc::now(),
            external_input_lease_generation:
                dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
            ssh_direct_observation_generation: dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
            hook_prompt_id: None,
            row_prompt_id: None,
            native_turn_id: None,
            steer_echo: false,
        };
        use super::super::{
            relay_observed_prompt_injected_prompt_decision, synthetic_start_wiring,
            task_notification_prompt,
        };
        let decision = relay_observed_prompt_injected_prompt_decision(&prompt.prompt);
        let observation = task_notification_prompt::observe(
            &h.shared,
            &prompt,
            h.channel_id,
            decision.injected_class,
        );
        synthetic_start_wiring::post_passive_prompt_notice(
            &h.shared,
            &prompt,
            h.channel_id,
            &decision,
            observation.as_ref(),
        )
        .await;

        assert!(
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL_ID).is_none(),
            "confirmed direct prompt must not create an inflight row"
        );
        assert_eq!(h.local_note_posts(), 1);
        assert_eq!(h.placeholder_posts(), 0);
        assert_eq!(h.messages().len(), 1);
        assert!(
            h.messages()[0]
                .1
                .contains("N1a direct prompt remains visible")
        );
        assert!(h.prompt_anchor(tmux).is_none());
        assert!(!h.relay_lease_present(tmux));
        assert!(h.mailbox().await.cancel_token.is_none());
        assert!(crate::services::discord::tui_direct_pending_start::load_all().is_empty());
        assert_eq!(
            h.shared
                .ui
                .placeholder_live_events
                .request_user_msg_id_for_test(h.channel_id),
            Some(existing_request),
            "notification-only observation must preserve the existing Discord request anchor"
        );
        assert!(h.unhandled_requests().is_empty());
    });
}

#[cfg(test)]
#[cfg(unix)]
#[path = "claude_idle_o_transition_tests.rs"]
pub(in crate::services::discord) mod claude_idle_o_transition;
