//! The HTTP wake-watch start through a dead Bound Herdr execution.
use super::missing_input::{
    append_terminal, assert_one_fresh_input, open_create_ports, pause_next_create,
    publish_fixture_hooks, publish_fresh_source, recording_runtime, seed_resume_cursor,
};
use super::*;
use crate::test_support::wait::poll_within;
use axum::http::StatusCode;

const ORIGIN: &str = "i8422-wake-watch-origin";
const DISCARDED: &str = "이 입력을 폐기했습니다";

async fn hosted(pool: &sqlx::PgPool) -> HostedRecord {
    let raw: Value =
        sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id=$1")
            .bind(CHANNEL.to_string())
            .fetch_one(pool)
            .await
            .unwrap();
    HostedRecord::decode(Some(&raw))
}

#[test]
fn a_dead_bound_wake_watch_start_launches_fresh_and_delivers_once_pg() {
    let fx = Fixture::new("dead-bound-cold-delivery", None);
    let launcher = Arc::new(Launcher::default());
    let (old_nonce, previous) = reconnect::launch(&fx, &launcher);
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = discord::router::intake_gate::busy_inject::test_support::open_gate(CHANNEL);
    let original_runtime;
    let mut intake = Intake::new(&fx, &previous);
    let _writer = crate::services::herdr_launch::force_writer_accepts(Some(true));
    original_runtime = recording_runtime(&mut intake, &fx, true);
    seed_resume_cursor(fx._root.path(), &previous);
    let _hook = crate::services::claude_tui::hook_server::publish_hook_endpoint(
        "http://127.0.0.1:1".into(),
    );
    open_create_ports(&fx);
    fx.rig.answer("pane.process_info", json!({"type":"ok"}));
    fx.rig.show_panes(&[]);
    let app = intake.runtime.block_on(async {
        intake
            .shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&ChannelId::new(CHANNEL))
            .unwrap()
            .session_id = None;
        super::http_start::app(&fx, &intake).await
    });
    let before = fx.rig.sends().len();
    let (command_seen, continue_create) = pause_next_create(&fx);
    let mut events = fx.ingress.state.subscribe();
    let (status, body) = intake.runtime.block_on(super::http_start::call_source(
        &app,
        "start",
        ORIGIN,
        "wake-watch",
    ));
    assert_eq!(status, StatusCode::OK, "{body}");
    let pending = fx
        .rt
        .block_on(poll_within(
            async || match hosted(&fx.pool).await {
                HostedRecord::Known(record)
                    if record.state == HostedState::Pending
                        && record.execution_nonce != old_nonce =>
                {
                    Ok(record)
                }
                other => Err(format!("hosted row {other:?}")),
            },
            LIMIT,
            "the retired channel reaches a fresh create",
        ))
        .unwrap();
    let context = crate::services::tui_prompt_dedupe::binding_context::execution_context(
        "claude",
        &pending.execution_nonce,
    )
    .unwrap();
    let session = context.expected_native_session_id.unwrap();
    let context_path = context_of(&pending.execution_nonce);
    crate::test_support::wait::recv_within(&command_seen, LIMIT);
    fx.rig.run_provider(&context_path, false);
    fx.rig.foreground(&[20]);
    fx.rig.show_panes(&[PANE]);
    continue_create.send(()).unwrap();
    fx.rt
        .block_on(poll_within(
            async || match hosted(&fx.pool).await {
                HostedRecord::Known(record)
                    if record.execution_nonce == pending.execution_nonce
                        && record.location.is_some() =>
                {
                    Ok(())
                }
                other => Err(format!("hosted row {other:?}")),
            },
            LIMIT,
            "the fresh execution records its location",
        ))
        .unwrap();
    let started = publish_fresh_source(&fx, session, &context_path, &previous, &mut events);
    fx.rt
        .block_on(poll_within(
            async || match fx.rig.sends().len() {
                n if n >= before + 3 => Ok(()),
                n => Err(format!("{n} sends, want {}", before + 3)),
            },
            LIMIT,
            "the fresh pane takes the resume",
        ))
        .unwrap();
    let sends = fx.rig.sends();
    let prompt = sends[before + 1]["text"]
        .as_str()
        .unwrap()
        .trim_start_matches("\u{1b}[200~")
        .trim_end_matches("\u{1b}[201~");
    let now = chrono::Utc::now().to_rfc3339();
    append(
        &started.path,
        &[
            json!({"type":"user","uuid":uuid(),"sessionId":started.session,"timestamp":now,
            "message":{"role":"user","content":prompt}}),
        ],
    );
    assert_eq!(
        started.hook(
            &fx,
            "UserPromptSubmit",
            &json!({"session_id":started.session,"transcript_path":started.path,"prompt":prompt}),
        ),
        202
    );
    append_terminal(&started, &uuid());
    publish_fixture_hooks(&mut events);
    intake
        .runtime
        .block_on(poll_within(
            async || match intake.mailbox.has_active_turn().await {
                Ok(false) => Ok(()),
                other => Err(format!("active turn {other:?}")),
            },
            LIMIT,
            "the delivered resume settles",
        ))
        .unwrap_or_else(|error| panic!("{error}, {}", intake.writer_state()));
    assert_one_fresh_input(&fx, before);
    assert!(matches!(fx.record(), HostedRecord::Known(record)
            if record.state == HostedState::Bound && record.execution_nonce == pending.execution_nonce));
    assert!(
        !intake
            ._api
            .take()
            .iter()
            .any(|call| call.contains(DISCARDED))
    );
    drop(intake);
    drop(original_runtime);
}
