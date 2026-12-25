use super::*;
use crate::services::claude_tui::readiness;
use crate::services::discord::queue_io::input_owner::held_watch;
use crate::services::discord::router::message_handler::provider_dispatch as dispatch;

fn restored(fx: &Fixture, started: &Started) {
    let mut end = crate::services::tui_turn_state::idle_compaction_tests::end_turn();
    end["sessionId"] = json!(started.session);
    end["timestamp"] = json!(chrono::Utc::now().to_rfc3339());
    let records = crate::services::tui_turn_state::idle_compaction_tests::tail();
    let records = records.into_iter().map(|mut record| {
        record["sessionId"] = json!(started.session);
        record
    });
    append(
        &started.path,
        &std::iter::once(end).chain(records).collect::<Vec<_>>(),
    );
    readiness::test_support::forget_session(fx.logical());
}

#[test]
fn a_restored_reply_with_no_active_turn_delivers_the_original_once_pg() {
    front_delivers_once(restored);
}

fn front_delivers_once(restore: impl FnOnce(&Fixture, &Started)) {
    let fx = Fixture::with_root(
        "restart-no-holder-ready",
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (_nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = crate::services::discord::router::intake_gate::busy_inject::test_support::open_gate(
        CHANNEL,
    );
    let intake = Intake::new(&fx, &started);
    restore(&fx, &started);
    let heads = late_tests::write_on_enter(&fx, &intake, &started.session, &started.path, false);
    intake.runtime.block_on(async {
        let front = intake.front().await;
        let original = front.1.clone();
        let start =
            dispatch::start_idle_for_test(intake.shared.clone(), ChannelId::new(CHANNEL), front);
        assert_eq!(tokio::time::timeout(LIMIT, start).await.unwrap(), Ok(()));
        let snapshot = source_input_settled(&intake, &original, &heads).await;
        assert!(snapshot["refused_fronts"].is_null() && snapshot["refused_inputs"].is_null());
        let sends = fx.rig.sends();
        assert_eq!(
            sends.len() - before,
            2,
            "the original is pasted and entered once"
        );
        assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
        assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
    });
}

#[test]
fn an_idle_pane_whose_identity_never_resolves_fails_without_sending_pg() {
    let fx = Fixture::with_root(
        "restart-identity-idle-unresolved",
        None,
        crate::config::TestRuntimeRootGuard::new(),
    );
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let _gate = crate::services::discord::router::intake_gate::busy_inject::test_support::open_gate(
        CHANNEL,
    );
    let intake = Intake::new(&fx, &started);
    restored(&fx, &started);
    assert!(crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(fx.logical()));
    let previous = started.path.with_extension("previous.jsonl");
    std::fs::rename(&started.path, &previous).unwrap();
    std::fs::copy(previous, &started.path).unwrap();
    let heads = late_tests::write_on_enter(&fx, &intake, &started.session, &started.path, false);
    intake.runtime.block_on(async {
        front_is_refused(&fx, &intake, before, &heads).await;
        assert!(
            !crate::services::tui_prompt_dedupe::admitted_herdr_source_at(
                CHANNEL,
                fx.logical(),
                &nonce,
            )
        );
    });
    assert_eq!(fx.row(), Some(HostedState::Bound));
}

async fn front_is_refused(
    fx: &Fixture,
    intake: &Intake,
    before: usize,
    heads: &Arc<Mutex<Vec<Value>>>,
) {
    let front = intake.front().await;
    let start =
        dispatch::start_idle_for_test(intake.shared.clone(), ChannelId::new(CHANNEL), front);
    assert!(tokio::time::timeout(LIMIT, start).await.unwrap().is_err());
    assert!(!held_watch::has_watch(CHANNEL));
    assert_eq!(fx.rig.sends().len(), before);
    assert!(heads.lock().unwrap().is_empty());
}
