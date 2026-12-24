//! A registered Herdr channel whose execution was retired starts its queued input once
//! through the real kickoff.

use crate::services::session_host;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::{CHANNEL_ID, RelayE2eHarness, wait_until};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;
use crate::services::herdr_launch::clear_epoch::test_support::{Point, watch};
use crate::services::provider::ProviderKind;
use crate::test_support::wait::{WAIT_CAP, await_within, recv_within};

const ORIGINAL: &str = "input arriving inside the settlement window [5340-m2a]";

/// The launch's one input typed, with Enter, the launch script prepared for session `tmux`.
fn assert_launch_typed_its_script(rig: &herdr::P11TerminationRig, tmux: &str, nonce: &str) {
    let writes = rig.writes_with_params();
    let typed: Vec<_> = writes
        .iter()
        .filter(|(method, params)| {
            method == "pane.send_input" && params["pane_id"] == herdr::LAUNCHED_PANE
        })
        .map(|(_, params)| params)
        .collect();
    let [params] = typed.as_slice() else {
        panic!("one launch input: {writes:?}");
    };
    assert_eq!(params["keys"], serde_json::json!(["enter"]), "{params}");
    let ext = crate::services::tmux_common::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT;
    let script = session_host::session_temp_path(tmux, ext);
    let context =
        crate::services::tui_prompt_dedupe::binding_context::context_path("claude", nonce).unwrap();
    let typed = crate::services::herdr_launch::HerdrLaunchCommand {
        cwd: std::path::PathBuf::new(),
        command: format!("bash {}", crate::services::process::shell_escape(&script)),
    }
    .with_exit_status(&context);
    assert_eq!(params["text"], typed.command.as_str(), "{params}");
    let body = std::fs::read_to_string(&script).unwrap_or_default();
    assert!(
        body.contains("\nexec "),
        "the script launches the provider: {body}"
    );
}

/// A registered Herdr channel whose execution was retired and has no session name
/// starts its first catch-up input once through the real kickoff.
#[test]
fn m2q_registered_herdr_channel_without_channel_name_starts_its_input_once_pg() {
    let path = concat!(
        module_path!(),
        "::m2q_registered_herdr_channel_without_channel_name_starts_its_input_once_pg"
    );
    if !herdr::in_child(path, CHANNEL_ID) {
        return;
    }
    let rig = herdr::P11TerminationRig::boot(CHANNEL_ID);
    let install = rig.thread_installer();
    install();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .on_thread_start(install)
        .build()
        .unwrap()
        .block_on(registered_retired(rig));
}

async fn launch_projected(pool: &sqlx::PgPool, session_key: &str) -> bool {
    matches!(
        load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(session_key)).await,
        HostedLookup::Found(row) if matches!(
            &row.record,
            HostedRecord::Known(record) if record.execution_nonce != herdr::EXECUTION
                && record.location.as_ref().is_some_and(|location| location.pane_id == herdr::LAUNCHED_PANE)
        )
    )
}

async fn registered_retired(rig: herdr::P11TerminationRig) {
    use super::registered_bootstrap_e2e::{
        FALLBACK, kick_off, recent_message_id, register_channel,
    };
    let mut database = None;
    let harness = RelayE2eHarness::start_unbound_on(async {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        database = Some(fixture);
        pool
    })
    .await;
    let database = database.expect("an isolated PostgreSQL database");
    let pool = harness.shared.pg_pool.clone().expect("PG-backed runtime");
    let (shared, channel) = (harness.shared.clone(), harness.channel_id);
    register_channel(&harness);
    harness.answer_placeholders_immediately();
    std::mem::forget(
        crate::services::claude_tui::hook_server::publish_hook_endpoint(
            "http://127.0.0.1:1".into(),
        ),
    );
    let o_store = crate::services::herdr_launch::o_store_for_test;
    let (store, era) = o_store(harness.root.path(), &[CHANNEL_ID]);
    let mut seeded = store.open_channel(&era, CHANNEL_ID).unwrap().unwrap();
    seeded.set_binding_checkpoint(3).unwrap();
    let provider = ProviderKind::Claude;
    let tmux = provider.build_tmux_session_name(FALLBACK);
    let build = crate::services::discord::adk_session::build_namespaced_session_key;
    let session_key = build(&shared.token_hash, &provider, &tmux);
    let retired = herdr::HostedState::Retired;
    let _switches = rig
        .bind(&pool, &shared.token_hash, &session_key, retired)
        .await;

    let id = recent_message_id();
    harness.seed_channel_history(&[(id, ORIGINAL, false)]);
    harness.run_catch_up().await;
    assert!(
        shared.core.lock().await.sessions.is_empty(),
        "no channel session"
    );
    {
        let map = crate::services::discord::host_defer_gate::tests::map_channel;
        map(&shared, channel, FALLBACK).await;
        let mut core = shared.core.lock().await;
        core.sessions.get_mut(&channel).unwrap().channel_name = None;
    }
    let queued: Vec<_> = harness
        .mailbox()
        .await
        .intervention_queue
        .iter()
        .map(|i| i.message_id.get())
        .collect();
    assert_eq!(queued, vec![id], "catch-up queued the input");
    let owner = rig
        .record_as((&shared.token_hash, &session_key), retired, "claude")
        .owner;
    let projecting = Arc::new(tokio::sync::Notify::new());
    let (release_projection, released) = mpsc::channel();
    let released = Mutex::new(released);
    let arrived = projecting.clone();
    let _hold_projection = watch(&owner, Point::Projecting, move || {
        arrived.notify_one();
        recv_within(&released.lock().unwrap(), WAIT_CAP);
    });
    assert!(
        kick_off(&harness).await,
        "the retired row lets the kickoff start the input"
    );

    let started = wait_until(Duration::from_secs(60), || {
        let writes = rig.writes();
        Box::pin(async move {
            writes
                .iter()
                .any(|(method, pane)| method == "pane.send_input" && pane == herdr::LAUNCHED_PANE)
        })
    })
    .await;
    assert!(started, "no Herdr start: {:?}", rig.writes());
    await_within(projecting.notified(), WAIT_CAP).await;
    assert!(
        !launch_projected(&pool, &session_key).await,
        "the pane input arrives before its execution is projected"
    );
    release_projection.send(()).unwrap();
    let settled = wait_until(WAIT_CAP, || {
        let durable_empty = harness.durable_queue().is_empty();
        let (shared, pool, session_key) = (shared.clone(), pool.clone(), session_key.clone());
        Box::pin(async move {
            durable_empty
                && super::mailbox_snapshot(&shared, channel)
                    .await
                    .intervention_queue
                    .is_empty()
                && launch_projected(&pool, &session_key).await
        })
    })
    .await;
    assert!(settled, "input {id} did not settle after Herdr accepted it");
    let writes = rig.writes();
    let methods: Vec<&str> = writes.iter().map(|(method, _)| method.as_str()).collect();
    assert_eq!(
        methods,
        [
            "workspace.create",
            "workspace.report_metadata",
            "workspace.rename",
            "pane.send_input"
        ],
        "{writes:?}"
    );
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only_result(
            &provider,
            channel.get(),
        )
        .unwrap()
        .is_none()
    );
    assert!(
        harness.mailbox().await.intervention_queue.is_empty(),
        "consumed from the queue"
    );
    assert!(
        harness.durable_queue().is_empty(),
        "consumed from the durable queue"
    );
    let row = herdr::row(&pool, &session_key).await;
    assert!(
        row.as_ref()
            .is_some_and(|(_, nonce)| nonce != herdr::EXECUTION),
        "the launch installed a new execution: {row:?}"
    );
    assert_launch_typed_its_script(&rig, &tmux, &row.unwrap().1);
    assert_eq!(
        harness.provider_starts(),
        0,
        "no other driver took the turn"
    );
    drop(harness);
    pool.close().await;
    database.drop().await;
}
