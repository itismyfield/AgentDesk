use super::*;
use crate::services::discord::admin_host_guard::tests::Recorder;
use crate::services::tui_prompt_dedupe as dedupe;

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
