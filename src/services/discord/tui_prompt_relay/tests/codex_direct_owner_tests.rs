use super::*;
use crate::services::discord::admin_host_guard::tests::Recorder;
use crate::services::discord::inflight;
use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding};

#[tokio::test(flavor = "current_thread")]
async fn codex_notice_after_admission_creates_no_second_turn() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _writer = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let api = Recorder::start().await;
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    Arc::get_mut(&mut shared).unwrap().health_registry = (&registry).into();
    let channel = ChannelId::new(5_704_111);
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    registry.register("codex".into(), shared.clone()).await;
    let _rest = crate::services::discord::shared_state::test_rest::install(api.http.clone());
    let mut prompt = local_control_prompt("codex-5704-notice", "notice-only prompt", "row-5704");
    prompt.provider = "codex".into();
    let decision = relay_observed_prompt_injected_prompt_decision(&prompt.prompt);
    let observation =
        task_notification_prompt::observe(&shared, &prompt, channel, decision.injected_class);
    synthetic_start_wiring::post_passive_prompt_notice(
        &shared,
        &prompt,
        channel,
        &decision,
        observation.as_ref(),
    )
    .await;
    let writes: Vec<_> = api
        .take()
        .into_iter()
        .filter(|call| !call.starts_with("GET "))
        .collect();
    let [post] = writes.as_slice() else {
        panic!("expected exactly one Codex notice: {writes:?}");
    };
    assert!(post.starts_with(&format!("POST /api/v10/channels/{channel}/messages ")));
    assert!(post.contains("notice-only prompt"));
    assert!(inflight::load_inflight_state_read_only(&ProviderKind::Codex, channel.get()).is_none());
    assert!(
        crate::services::discord::mailbox_snapshot(&shared, channel)
            .await
            .cancel_token
            .is_none()
    );
    assert!(
        dedupe::external_input_relay_lease("codex", &prompt.tmux_session_name, channel.get())
            .is_none()
    );
}

#[test]
fn codex_idle_scan_cannot_adopt_an_existing_row_from_a_bare_mapping() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("native-rollout.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"native-source\"}}\n",
    )
    .unwrap();
    dedupe::run_serial_test(async {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(5_704_300);
        let logical = "codex-5704-stale";
        let source = TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::CodexTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some("native-source".into()),
            last_offset: 0,
            relay_last_offset: None,
        };
        dedupe::register_tmux_runtime_binding(logical, source.clone());
        dedupe::register_tmux_channel(logical, channel.get());
        let mut row = InflightTurnState::new(
            ProviderKind::Codex,
            channel.get(),
            None,
            TUI_DIRECT_SYNTHETIC_OWNER_USER_ID,
            channel.get() + 1,
            channel.get() + 1,
            "previous input".into(),
            source.session_id.clone(),
            Some(logical.into()),
            Some(source.output_path.clone()),
            None,
            0,
        );
        row.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
        row.turn_source = TurnSource::ExternalAdopted;
        row.rebind_origin = true;
        row.turn_nonce = Some("previous-episode".into());
        row.full_response = "existing native body".into();
        inflight::save_inflight_state(&row).unwrap();
        let current = || {
            serde_json::to_value(
                inflight::load_inflight_state_read_only(&ProviderKind::Codex, channel.get())
                    .unwrap(),
            )
            .unwrap()
        };
        let before = current();
        let mut next = tokio::time::Instant::now() + Duration::from_secs(30);
        let found = super::super::source_tick::codex_source_phase(&shared, &mut next).await;
        assert!(
            !found
                .iter()
                .any(|candidate| candidate.channel_id == channel)
        );
        assert_eq!(current(), before);
        assert!(dedupe::external_input_relay_lease("codex", logical, channel.get()).is_none());
        dedupe::clear_tmux_runtime_binding(logical);
    });
}
