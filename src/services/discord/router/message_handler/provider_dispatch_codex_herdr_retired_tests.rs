//! The input the restart reader releases for a channel's own Retired Codex execution reaches the
//! owner dispatch and starts one new execution: one create, one prompt, one submit, then Bound.

use super::*;
use crate::services::tui_o::store::codex_end::EndStore;
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, PreparedIncarnation, stable_host_identity,
};

const RETIRED: &str = "fedcba9876543210fedcba9876543210";

// The restart reader's test proves the input is released untouched; this proves its dispatch over
// that Retired row launches and submits exactly once.
#[test]
fn a_retired_codex_row_starts_one_new_execution_that_takes_its_input_once_and_binds_pg() {
    let fx = Fixture::admitted("retired-restart");
    let _host = Guard::set_value_after_shared_test_env_lock("AGENTDESK_INSTANCE_ID", NODE.as_ref());
    let mut retired = crate::db::dispatched_sessions::hosted_execution::test_support::record(
        &fx.owner,
        RETIRED,
        HostedState::Bound,
    );
    if let Some(expected) = retired.expected.as_mut() {
        expected.binding_provider = "codex".into();
    }
    let location = retired.location.as_mut().unwrap();
    location.execution_node = NODE.into();
    location.endpoint_config_key = KEY.into();
    location.socket_addr = fx.rig.socket().display().to_string();
    location.named_session = SESSION.into();
    seed_clear_end(&fx, &retired);
    retired.state = HostedState::Retired;
    fx.rt.block_on(async {
        sqlx::query("UPDATE sessions SET hosted_execution = $1 WHERE channel_id = $2")
            .bind(serde_json::to_value(&retired).unwrap())
            .bind(CHANNEL.to_string())
            .execute(&fx.pool)
            .await
            .unwrap();
    });
    let launcher = Arc::new(Launcher::default());
    let ports = fx.ports(&launcher);
    let launched = Mutex::new(None);
    let row = HostedRecord::Known(retired);
    let (result, messages) = fx.turn(&row, &ports, || {
        let Some(nonce) = fx.start_provider(&launcher, true) else {
            return;
        };
        wait_for(&fx.finished, "the prompt", || fx.rig.sends().len() == 2);
        *launched.lock().unwrap() = fx.answer(&nonce).map(|_| nonce);
    });
    assert_eq!(result, Ok(()));
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1, "one create");
    assert_eq!(fx.rig.sends(), prompt_sends(), "one prompt, one submit");
    let nonce = launched
        .into_inner()
        .unwrap()
        .expect("the new execution started");
    assert_ne!(nonce, RETIRED, "a new execution, not the retired one");
    let root = crate::config::runtime_root().unwrap();
    let records = EndStore::Herdr.read(&root, CHANNEL).unwrap();
    let (end, seal) = (&records[0], records[0].successor.as_ref().unwrap());
    assert_eq!(end.execution_nonce, RETIRED);
    assert_eq!(seal.execution_nonce, nonce);
    assert_ne!(seal.source, end.source);
    match fx.record() {
        HostedRecord::Known(record) => {
            assert_eq!(record.state, HostedState::Bound);
            assert_eq!(record.execution_nonce, nonce);
        }
        other => panic!("{other:?}"),
    }
    assert!(
        messages
            .iter()
            .any(|m| matches!(m, StreamMessage::Text { content } if content.trim() == "답")),
        "{messages:?}"
    );
}

fn seed_clear_end(fx: &Fixture, bound: &HostedExecution) {
    use crate::services::tui_prompt_dedupe as dedupe;
    let sessions = fx.home.join("sessions");
    let context = BindingContext {
        schema: 1,
        provider: "codex".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: RETIRED.into(),
        tmux_session: fx.logical().into(),
        channel_id: Some(CHANNEL),
        owner_runtime_root: crate::services::tmux_common::current_tmux_owner_marker(),
        host: stable_host_identity(),
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: Some(sessions.clone()),
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    };
    let prepared = PreparedIncarnation::create(context).unwrap();
    crate::services::tmux_common::spawn_markers::stamp_spawn_markers(fx.logical(), Some(&prepared))
        .unwrap();
    dedupe::install_herdr_execution(fx.logical(), RETIRED);
    dedupe::register_provider_session("codex", fx.logical(), fx.logical());
    dedupe::register_codex_herdr_placeholder(fx.logical(), CHANNEL);
    let native = uuid::Uuid::new_v4().to_string();
    let path = fx.rollout(&native);
    assert_eq!(fx.session_start(&prepared.path, &native, &path), 202);
    crate::services::codex_tui::execution_end::herdr::record_clear(CHANNEL, bound).unwrap();
}
