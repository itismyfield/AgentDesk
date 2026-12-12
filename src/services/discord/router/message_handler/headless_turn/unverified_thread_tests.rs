//! A headless turn into a thread whose stored Claude session nothing verified starts fresh.
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::platform::tmux::PaneLiveness;
use crate::services::tmux_diagnostics::PaneLivenessOverrideGuard as Pane;
use crate::services::tui_o::cutover::test_override::force_candidates;

#[test]
fn persistent_herdr_routine_uses_verified_thread_key_pg() {
    if !api_child(concat!(
        module_path!(),
        "::persistent_herdr_routine_uses_verified_thread_key_pg"
    )) {
        return;
    }
    crate::services::discord::router::message_handler::provider_dispatch::herdr_tests::run_persistent_thread_routine();
}

#[tokio::test]
async fn an_api_turn_into_an_unverified_thread_starts_fresh_pg() {
    if !api_child(&format!(
        "{TEST}unverified_thread_tests::an_api_turn_into_an_unverified_thread_starts_fresh_pg"
    )) {
        return;
    }
    let fixture = fixture().await;
    fixture._tmux.serve(Tmux::Missing);
    let _policy = force_candidates(&[(PRIMARY.get(), ClaudeTui)]);
    // The headless start records the relationship from its checked Discord response.
    fixture.discord.unname_channel(THREAD.get());
    fixture.discord.add_thread(THREAD.get(), PRIMARY.get());
    let pane = ProviderKind::Claude.build_tmux_session_name("thread-agent");
    let _gone = Pane::set(&pane, PaneLiveness::DeadOrAbsent);
    let started = start_reserved_headless_agent_turn_with_owner_channel(
        &fixture.registry,
        THREAD,
        THREAD,
        ProviderKind::Claude,
        "post the result to the main channel".to_string(),
        Some("api".into()),
        None,
        Some("thread-agent".to_string()),
        None,
        reserve_headless_agent_turn(THREAD),
    )
    .await;
    assert!(started.is_ok(), "{:?}", started.err());
    let row = load_inflight_state_read_only(&ProviderKind::Claude, THREAD.get()).unwrap();
    let cached = fixture.shared.core.lock().await.sessions[&THREAD]
        .session_id
        .clone();
    assert_eq!((row.session_id, cached), (None, None));
    turn_ended(&fixture, THREAD).await;
}
