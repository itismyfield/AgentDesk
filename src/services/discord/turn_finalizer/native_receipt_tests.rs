use super::*;

#[tokio::test]
async fn a_restored_queued_command_opens_the_boot_gate_after_its_turn_ends_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_finalizer::native_prepare;
    use serde_json::json;
    use std::io::Write;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let mut shared = b2b_shared(Some(pool.clone()));
    let channel = ChannelId::new(8289004);
    let namespace = format!("claude/{}", shared.token_hash);
    let f = Fixture::at_namespace(
        root.join("injected_frames.json"),
        channel.get(),
        channel.get() + 1,
        false,
        json!({"host":"herdr", "owner":"fixture-pane", "execution_nonce":"incarnation-1"}),
        &namespace,
    );
    let source = f.ticket.source.as_ref().unwrap();
    let frame = f.input["payload"]["frame"].as_str().unwrap();
    let pasted = format!("<pasted_content id=\"abcd\">\n{frame}\n</pasted_content id=\"abcd\">");
    let answer = |id, text| {
        json!({
            "type":"assistant", "uuid":id, "sessionId":"native", "apiBlockIndex":0,
            "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                       "content":[{"type":"text", "text":text}]}
        })
    };
    let close = json!({"type":"system", "subtype":"turn_duration"});
    let mut transcript = std::fs::File::create(&source.transcript).unwrap();
    let rows = [
        json!({"type":"attachment", "uuid":"note", "attachment":{
            "type":"queued_command", "prompt":pasted, "commandMode":"task-notification",
            "origin":{"kind":"task-notification"}
        }}),
        answer("note-answer", "task done"),
        close.clone(),
        json!({"type":"queue-operation", "operation":"enqueue", "content":pasted}),
        json!({"type":"queue-operation", "operation":"remove", "content":pasted}),
    ];
    for row in rows {
        writeln!(transcript, "{row}").unwrap();
    }
    f.history
        .note_native_any_key(&namespace, &f.ticket)
        .unwrap();
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    native_prepare::BootInputs::prepare_off_worker(root.clone(), 2)
        .await
        .unwrap()
        .restore(&shared)
        .await
        .unwrap();
    assert!(!shared.turn_finalizer.native_boot_ready(channel).await);
    assert!(native_prepare::boot_ready(&shared, channel).await);

    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    capture.poll(&shared).await;
    let removal = f.history.native_settlement(&namespace, &f.ticket).unwrap();
    assert_eq!(
        removal.outcome, None,
        "bare remove at EOF must remain unsettled"
    );
    assert!(native_prepare::boot_ready(&shared, channel).await);

    let command = json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
        "type":"queued_command", "prompt":pasted, "commandMode":"prompt"
    }});
    writeln!(
        transcript,
        "{command}\n{}",
        answer("own-answer", "the queued answer")
    )
    .unwrap();
    capture.poll(&shared).await;
    assert!(
        !shared.turn_finalizer.native_boot_ready(channel).await,
        "an open command still awaits settlement"
    );
    let registration = &f.history.native_classification_registrations().unwrap()[0];
    assert_eq!(registration.receipts, ["own-command"]);

    writeln!(transcript, "{close}").unwrap();
    capture.poll(&shared).await;
    let settled = f.history.native_settlement(&namespace, &f.ticket).unwrap();
    let outcome = settled.outcome.expect("the queued command's turn ended");
    assert_eq!(outcome.disposition, Disposition::Executed);
    assert_eq!(
        outcome.extra["native_proof"]["membership_row"],
        "own-command"
    );
    assert!(settled.cleanup_complete);
    assert!(shared.turn_finalizer.native_boot_ready(channel).await);
    assert!(native_prepare::boot_ready(&shared, channel).await);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_busy_paste_absorbed_after_a_contentless_enqueue_is_delivered_across_restart_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_finalizer::native_prepare;
    use crate::services::tui_input::human_frame::history::v2::native_delivery::Delivered;
    use serde_json::json;
    use std::io::Write;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let mut shared = b2b_shared(Some(pool.clone()));
    let channel = ChannelId::new(8487004);
    let namespace = format!("claude/{}", shared.token_hash);
    let frames = root.join("injected_frames.json");
    let f = Fixture::at_namespace(
        frames.clone(),
        channel.get(),
        channel.get() + 1,
        false,
        json!({"host":"herdr", "owner":"fixture-pane", "execution_nonce":"incarnation-1"}),
        &namespace,
    );
    let source = f.ticket.source.as_ref().unwrap();
    let frame = f.input["payload"]["frame"].as_str().unwrap();
    let pasted = format!("<pasted_content id=\"abcd\">\n{frame}\n</pasted_content id=\"abcd\">");
    let user = |id, text| json!({"type":"user", "uuid":id, "sessionId":"native", "message":{"content":text}});
    let answer = |id, text| {
        json!({
            "type":"assistant", "uuid":id, "sessionId":"native", "apiBlockIndex":0,
            "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                       "content":[{"type":"text", "text":text}]}
        })
    };
    let queue =
        |operation| json!({"type":"queue-operation", "operation":operation, "sessionId":"native"});
    let close = json!({"type":"system", "subtype":"turn_duration"});
    let mut absorbed = queue("remove");
    absorbed["content"] = json!(pasted);
    absorbed["reason"] = json!("absorbed_mid_turn");
    let mut enqueue = queue("enqueue");
    enqueue["content"] = json!(pasted);
    let slot = [
        queue("enqueue"),
        queue("dequeue"),
        user("slot-turn", "slot turn"),
    ];
    let absorption = [
        enqueue,
        absorbed,
        json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
            "type":"queued_command", "prompt":pasted, "commandMode":"prompt",
            "origin":{"kind":"human"}
        }}),
        answer("own-answer", "the absorbed answer"),
        close,
    ];
    let mut transcript = std::fs::File::create(&source.transcript).unwrap();
    for row in slot {
        writeln!(transcript, "{row}").unwrap();
    }
    f.history
        .note_native_any_key(&namespace, &f.ticket)
        .unwrap();
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    native_prepare::BootInputs::prepare_off_worker(root.clone(), 2)
        .await
        .unwrap()
        .restore(&shared)
        .await
        .unwrap();

    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    capture.poll(&shared).await;
    for row in absorption {
        writeln!(transcript, "{row}").unwrap();
    }
    capture.poll(&shared).await;
    let settled = f.history.native_settlement(&namespace, &f.ticket).unwrap();
    let outcome = settled.outcome.expect("the absorbed input's turn ended");
    assert_eq!(outcome.disposition, Disposition::Executed);
    assert!(
        Delivered::read(&frames, "claude")
            .unwrap()
            .contains(channel.get(), channel.get() + 1),
        "the delivered message carries the evidence boot custody reads"
    );
    pool.close().await;
    db.drop().await;
}

/// A native completion commits its row's terminal with the origin it consumed, kept through a
/// rewrite of the row, before the cleanup removes the row.
#[tokio::test]
async fn native_completion_commits_the_row_origin_before_removing_it_pg() {
    use crate::services::discord::inflight;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let dir = tempfile::tempdir_in(runtime.path().join("runtime")).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::at(dir.path().join("frames.json"), 8289001, true);
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    let mut row = b2b_row(&f);
    row.input_origin_ids = vec!["dlg:8289:native".into()];
    inflight::save_inflight_state(&row).unwrap();
    let mut row = inflight::load_inflight_state(&ProviderKind::Claude, row.channel_id).unwrap();
    row.full_response = "streamed".into();
    inflight::save_inflight_state(&row).unwrap();
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        key,
        Some(actor),
        &shared,
    )
    .await
    .unwrap();
    prepared.any_key(&f.history).unwrap();
    let (batch, target) = (b2b_batch(&f), &f.ticket.source.as_ref().unwrap().target);
    let cleanup = prepared
        .admit(&batch, &batch, 0, target, &f.history, &shared)
        .await
        .unwrap();
    assert!(b2b_submit(&shared, cleanup, &f.history).await.unwrap());
    assert!(inflight::load_inflight_state(&ProviderKind::Claude, row.channel_id).is_none());
    let receipt: (Vec<String>, Option<String>) = sqlx::query_as(
        "SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1",
    )
    .bind(format!("discord:{}:{}", key.channel_id, key.user_msg_id))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        receipt,
        (vec!["dlg:8289:native".into()], Some("completed".into()))
    );
    pool.close().await;
    db.drop().await;
}

/// A native completion whose receipt could not commit keeps its row marked through a restart:
/// boot proceeds while PG is still down, and the next boot settles the receipt and the row.
#[tokio::test]
async fn native_receipt_debt_survives_restart_without_holding_boot_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::inflight;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let f = Fixture::at(root.join("injected_frames.json"), 8289002, true);
    let live = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &live).await;
    let mut row = b2b_row(&f);
    row.input_origin_ids = vec!["dlg:8289:restart".into()];
    inflight::save_inflight_state(&row).unwrap();
    let outage = "CREATE OR REPLACE FUNCTION i8289_down() RETURNS trigger LANGUAGE plpgsql AS
        $$ BEGIN RAISE EXCEPTION 'pg down'; END $$;
        CREATE TRIGGER i8289_down BEFORE INSERT OR UPDATE ON turns
        FOR EACH ROW EXECUTE FUNCTION i8289_down();";
    sqlx::raw_sql(outage).execute(&pool).await.unwrap();
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        key,
        Some(actor),
        &live,
    )
    .await
    .unwrap();
    prepared.any_key(&f.history).unwrap();
    let (batch, target) = (b2b_batch(&f), &f.ticket.source.as_ref().unwrap().target);
    let cleanup = prepared
        .admit(&batch, &batch, 0, target, &f.history, &live)
        .await
        .unwrap();
    assert!(!b2b_submit(&live, cleanup, &f.history).await.unwrap());
    inflight::mark_restart_mode_blocking(
        ProviderKind::Claude,
        crate::domain::lifecycle::InflightRestartMode::DrainRestart,
    )
    .await;
    let on_disk = || inflight::load_inflight_state_read_only(&ProviderKind::Claude, row.channel_id);
    assert!(on_disk().is_some_and(|row| row.terminal_receipt.is_some()));
    for (generation, down) in [(2, true), (3, false)] {
        if !down {
            sqlx::raw_sql("DROP TRIGGER i8289_down ON turns")
                .execute(&pool)
                .await
                .unwrap();
        }
        let mut shared = b2b_shared(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = generation;
        let plan =
            crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare_off_worker(root.clone(), generation)
                .await
                .unwrap();
        let reaped = inflight::reap_inflight_rows_at_boot_blocking(
            &ProviderKind::Claude,
            Some(pool.clone()),
        )
        .await;
        assert!(reaped.native_preparation_complete());
        plan.restore(&shared).await.unwrap();
        assert_eq!(on_disk().is_some(), down, "boot {generation}");
    }
    let receipt: (Vec<String>, Option<String>) = sqlx::query_as(
        "SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1",
    )
    .bind(format!("discord:{}:{}", key.channel_id, key.user_msg_id))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        receipt,
        (vec!["dlg:8289:restart".into()], Some("completed".into()))
    );
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .cleanup_complete
    );
    pool.close().await;
    db.drop().await;
}

/// A native result that lands after shutdown marked its row DrainRestart: once the receipt
/// commits (live, or at boot after PG recovers), the next generation boots and removes the row.
#[tokio::test]
async fn native_result_after_restart_mark_settles_at_next_boot_pg() {
    use crate::services::discord::{inflight, runtime_store::set_process_generation_for_tests};
    for down in [false, true] {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        set_process_generation_for_tests(Some(1));
        let root = runtime.path().join("runtime");
        let f = Fixture::at(root.join("injected_frames.json"), 8289003, true);
        let live = b2b_shared(Some(pool.clone()));
        let (key, actor) = b2b_active(&f, &live).await;
        let mut row = b2b_row(&f);
        row.input_origin_ids = vec!["dlg:8289:marked".into()];
        inflight::save_inflight_state(&row).unwrap();
        let prepared = NativePrepared::capture(
            &f.history,
            "native-fixture",
            f.ticket.clone(),
            key,
            Some(actor),
            &live,
        )
        .await
        .unwrap();
        prepared.any_key(&f.history).unwrap();
        let (batch, target) = (b2b_batch(&f), &f.ticket.source.as_ref().unwrap().target);
        let cleanup = prepared
            .admit(&batch, &batch, 0, target, &f.history, &live)
            .await
            .unwrap();
        inflight::mark_restart_mode_blocking(
            ProviderKind::Claude,
            crate::domain::lifecycle::InflightRestartMode::DrainRestart,
        )
        .await;
        let on_disk =
            || inflight::load_inflight_state_read_only(&ProviderKind::Claude, row.channel_id);
        assert!(on_disk().is_some_and(|row| row.restart_mode.is_some()));
        let outage = "CREATE FUNCTION i8289_down() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN RAISE EXCEPTION 'pg down'; END $$;
            CREATE TRIGGER i8289_down BEFORE INSERT OR UPDATE ON turns
            FOR EACH ROW EXECUTE FUNCTION i8289_down();";
        if down {
            sqlx::raw_sql(outage).execute(&pool).await.unwrap();
        }
        assert!(!b2b_submit(&live, cleanup, &f.history).await.unwrap());
        assert!(on_disk().is_some_and(|row| row.terminal_receipt.is_some() == down));
        if down {
            sqlx::raw_sql("DROP TRIGGER i8289_down ON turns")
                .execute(&pool)
                .await
                .unwrap();
        }
        set_process_generation_for_tests(Some(2));
        let mut shared = b2b_shared(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        let plan = crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare_off_worker(root.clone(), 2)
            .await
            .unwrap();
        let reaped = inflight::reap_inflight_rows_at_boot_blocking(
            &ProviderKind::Claude,
            Some(pool.clone()),
        )
        .await;
        assert!(reaped.native_preparation_complete());
        let booted = plan.restore(&shared).await;
        set_process_generation_for_tests(None);
        booted.unwrap();
        assert!(on_disk().is_none(), "down={down}");
        let receipts: Vec<(Vec<String>, Option<String>)> = sqlx::query_as(
            "SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1",
        )
        .bind(format!("discord:{}:{}", key.channel_id, key.user_msg_id))
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            receipts,
            vec![(vec!["dlg:8289:marked".into()], Some("completed".into()))]
        );
        assert!(
            f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .cleanup_complete
        );
        pool.close().await;
        db.drop().await;
    }
}

use crate::services::claude_tui::hook_server::observation_ingress::tests::{Ingress, claude, uuid};
use crate::services::discord::{self, queue_io::input_owner::admission};
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::services::tui_o::writer::host;
use crate::services::tui_prompt_dedupe::{binding_context::PreparedIncarnation, binding_events};
use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering;

const CHANNEL: u64 = 9_054_401;
const LABEL: &str = "receipt-kickoff";
const ORIGINAL: &str = "C 원문 그대로 전달";

#[test]
fn an_old_receipt_beside_a_not_sent_sibling_does_not_hold_the_next_turn_open_pg() {
    use crate::config::TestEnvVarGuard as Guard;
    use crate::services::herdr_admission;
    use crate::services::tui_o::{
        channel_policy::{Adoption, BootChannels},
        cutover::test_override,
    };

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let _home = Guard::set_path_after_shared_test_env_lock("CLAUDE_CONFIG_DIR", runtime.path());
    let _tmux = discord::host_defer_gate::tests::ScriptedTmux::install();
    let ingress = Ingress::new();
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let bin = runtime.path().join("claude");
    std::fs::write(&bin, "#!/bin/sh\necho '2.1.0 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let _bin = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &bin);
    let config: crate::config::Config = serde_json::from_value(json!({
        "server":{},"providers":{"claude":{"runtime":"tui"}},
        "agents":[{"id":"receipt","name":"Receipt","provider":"claude",
            "channels":{"claude":{"id":CHANNEL.to_string(),"name":LABEL,"runtime":"tui"}}}],
        "cluster":{"instance_id":NODE},"runtime":{"herdr_turn_enabled":true},
        "session_hosts":{"herdr":{"endpoints":{(KEY):{"execution_node":NODE,"socket_path":rig.socket(),
            "herdr_home":"/adk/herdr","herdr_session":SESSION}},"channels":{(CHANNEL.to_string()):KEY}}},
        "tui_o":{"writer":{"channels":[CHANNEL]},"turn":{"all_owned":false}}
    })).unwrap();
    let path = runtime.path().join("receipt-fixture.yml");
    std::fs::write(&path, serde_yaml::to_string(&config).unwrap()).unwrap();
    let _configured = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &path);
    let _routing = Guard::set_value_after_shared_test_env_lock(
        "ADK_INTAKE_ROUTING_MODE",
        std::ffi::OsStr::new("disabled"),
    );
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    crate::config_live_reload::install(config.clone());
    let boot = BootChannels::validate(&config)
        .unwrap()
        .adopted(Adoption::Pending);
    let dir = binding_events::test_root();
    let stop = runtime.path().join("admission-stop");
    let setup = move || {
        binding_events::set_test_root(dir.as_deref());
        (
            test_override::force_boot(boot.clone()),
            herdr_admission::force_for_test(herdr_admission::Admission::new(
                true,
                Some(stop.clone()),
            )),
            crate::config::session_hosts::force_config_for_test(&config),
        )
    };
    let _guards = setup();
    thread_local! {
        static WORKER: std::cell::RefCell<Option<Box<dyn std::any::Any>>> = const { std::cell::RefCell::new(None) };
    }
    let install = rig.thread_installer(NODE, KEY, rig.socket(), SESSION);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            install();
            WORKER.with(|slot| *slot.borrow_mut() = Some(Box::new(setup())));
        })
        .on_thread_stop(|| WORKER.with(|slot| *slot.borrow_mut() = None))
        .build()
        .unwrap()
        .block_on(receipt_kickoff(runtime.path(), &rig, &ingress));
}

async fn receipt_pane(
    shared: &Arc<SharedData>,
    pool: &sqlx::PgPool,
    rig: &HerdrRig,
    ingress: &Ingress,
    dir: &Path,
) -> (host::ManagedWriterHandle, oneshot::Receiver<()>) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLocation, HostedState, test_support,
    };
    use crate::services::tui_o::{
        cutover, ownership::OwnershipGate, shadow::binding_reader::source_id_for,
    };
    let channel = ChannelId::new(CHANNEL);
    let session = uuid();
    let logical = ProviderKind::Claude.build_tmux_session_name(LABEL);
    let launch =
        PreparedIncarnation::prepare("claude", &logical, Some(CHANNEL), Some(&session), false)
            .unwrap();
    let nonce = &launch.context.execution_nonce;
    let path = ingress.path(&session);
    std::fs::write(&path, "").unwrap();
    let source = source_id_for(&session, &path).unwrap();
    let io = host::test_io::TestHost::new([(CHANNEL, source.clone())]);
    io.sessions.lock().unwrap().insert(CHANNEL, logical.clone());
    let gate = Arc::new(OwnershipGate::default());
    let mut hosts = host::start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        || host::HostParts {
            io: io.clone(),
            runtime_root: crate::config::runtime_root(),
            gate: gate.clone(),
            readiness: host::process_readiness(),
        },
    );
    gate.acquired();
    let writer = hosts.pop().unwrap();
    poll_within(
        async || {
            host::channel_accepts(CHANNEL)
                .then_some(())
                .ok_or_else(|| format!("{:?}", io.alarms.0.lock().unwrap()))
        },
        WAIT_CAP,
        "the writer accepts the next input",
    )
    .await
    .unwrap();
    discord::host_defer_gate::tests::map_channel(shared, channel, LABEL).await;
    {
        let mut core = shared.core.lock().await;
        let s = core.sessions.get_mut(&channel).unwrap();
        s.current_path = Some(dir.display().to_string());
        s.session_id = Some(session.clone());
    }
    let key =
        discord::adk_session::build_adk_session_key(shared, channel, &ProviderKind::Claude, None)
            .await
            .unwrap();
    let mut owner = test_support::owner(&CHANNEL.to_string());
    owner.logical_key = logical.clone();
    owner.owner_node = NODE.into();
    owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
    let mut record = test_support::record(&owner, nonce, HostedState::Bound);
    record.expected = Some(rig.expected(nonce));
    record.location = Some(HostedLocation {
        host: "herdr".into(),
        execution_node: NODE.into(),
        endpoint_config_key: KEY.into(),
        socket_addr: rig.socket().display().to_string(),
        named_session: SESSION.into(),
        pane_id: PANE.into(),
    });
    sqlx::query("INSERT INTO sessions(session_key,provider,status,identity_kind,discord_token_hash,channel_id,hosted_execution) VALUES ($1,'claude','idle','discord_channel',$2,$3,$4)")
        .bind(&key).bind(&shared.token_hash).bind(CHANNEL.to_string()).bind(test_support::wire(&record)).execute(pool).await.unwrap();
    rig.run_provider(&launch.path, false);
    rig.show_panes(&[PANE]);
    let screen = Path::new(crate::runtime_layout::REPO_ROOT)
        .join("tests/fixtures/tui_input/claude-2.1.293-idle.txt");
    rig.answer("pane.read", json!({"type":"pane_read","read":{
        "pane_id":PANE, "source":"recent_unwrapped","text":std::fs::read_to_string(screen).unwrap(),
        "revision":1,"truncated":false
    }}));
    for (ext, value) in [("host_kind", "herdr"), ("spawn_nonce", nonce.as_str())] {
        let marker = crate::services::session_host::session_temp_path(&logical, ext);
        std::fs::write(marker, value).unwrap();
    }
    assert_eq!(path, ingress.transcript(&session));
    let binding = claude(&path, &session);
    let proposal = binding_events::Proposal::for_binding_for_test(
        Some(CHANNEL),
        &logical,
        &binding,
        None,
        binding_events::CauseSource::Hook(binding_events::BindingCause::Startup),
    )
    .unwrap();
    binding_events::record_verified(&proposal, &source).unwrap();
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(&logical, binding);
    crate::services::claude_tui::readiness::test_support::pre_source(&logical, &path);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let mut answer = move |body: &str| {
        let now = chrono::Utc::now().to_rfc3339();
        for row in [
            json!({"type":"user","uuid":uuid(),"sessionId":session,"timestamp":now,"message":{"role":"user","content":body}}),
            json!({"type":"assistant","uuid":uuid(),"sessionId":session,"timestamp":now,"apiBlockIndex":0,"message":{"id":uuid(),"role":"assistant","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}}),
            json!({"type":"system","subtype":"turn_duration","sessionId":session,"timestamp":now}),
        ] {
            writeln!(file, "{row}").unwrap();
        }
    };
    answer("prior");
    let (tx, rx) = oneshot::channel();
    let mut signal = Some(tx);
    let mut pasted = String::new();
    rig.on_send(move |params| {
        if let Some(text) = params["text"].as_str() {
            pasted = text
                .trim_start_matches("\u{1b}[200~")
                .trim_end_matches("\u{1b}[201~")
                .into();
        }
        if params["keys"] == json!(["enter"]) {
            answer(&pasted);
            if let Some(tx) = signal.take() {
                let _ = tx.send(());
            }
        }
    });
    (writer, rx)
}

async fn receipt_kickoff(dir: &Path, rig: &HerdrRig, ingress: &Ingress) {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_finalizer::native_prepare;
    use crate::services::tui_input::human_frame::history::v2::native::{Episode, Ticket};
    use discord::{
        queue_io::cancel_backstop_test_support as probe, tui_prompt_relay::relay_e2e::discord_mock,
    };
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = dir.join("runtime");
    let mut shared = b2b_shared(Some(pool.clone()));
    let channel = ChannelId::new(CHANNEL);
    let api = discord::admin_host_guard::tests::Recorder::start().await;
    let own = Arc::get_mut(&mut shared).unwrap();
    own.restart.current_generation = 2;
    own.provider = ProviderKind::Claude;
    own.token_hash = crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN.into();
    own.api_port = api.port;
    shared.settings.write().await.provider = ProviderKind::Claude;
    shared.restart.reconcile_done.store(true, Ordering::Release);
    let generation = discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "2").unwrap();
    let mock = discord_mock::DiscordMockState::new();
    mock.park_first_placeholder.store(false, Ordering::SeqCst);
    mock.allow_channel(CHANNEL);
    mock.allow_channel(CHANNEL + 10);
    mock.name_channel(CHANNEL, LABEL);
    let (proxy, gateway, server) = discord_mock::start(mock).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    discord::ready_gateway_for_test(&shared, ctx);
    let (writer, entered) = receipt_pane(&shared, &pool, rig, ingress, dir).await;
    let namespace = "native-fixture";
    let frames = root.join("injected_frames.json");
    let target =
        |execution| json!({"host":"herdr", "owner":"fixture-pane", "execution_nonce":execution});
    let sibling = Fixture::at_execution(frames.clone(), channel.get(), false, "incarnation-0");
    sibling
        .history
        .native_not_sent_blocking(namespace, &sibling.ticket)
        .unwrap();
    let old = Fixture::at_execution(frames, channel.get(), false, "incarnation-1");
    let not_sent = old
        .history
        .native_settlement(namespace, &sibling.ticket)
        .unwrap();
    assert!(not_sent.not_sent() && not_sent.outcome.is_none());
    let source = old.ticket.source.as_ref().unwrap().clone();
    let frame = old.input["payload"]["frame"].as_str().unwrap();
    let pasted = format!("<pasted_content id=\"abcd\">\n{frame}\n</pasted_content id=\"abcd\">");
    let user = |id, text| json!({"type":"user", "uuid":id, "sessionId":"native", "message":{"content":text}});
    let answer = |id, text| {
        json!({
            "type":"assistant", "uuid":id, "sessionId":"native", "apiBlockIndex":0,
            "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                       "content":[{"type":"text", "text":text}]}
        })
    };
    let queue =
        |operation| json!({"type":"queue-operation", "operation":operation, "sessionId":"native"});
    let close = json!({"type":"system", "subtype":"turn_duration"});
    let mut absorbed = queue("remove");
    absorbed["content"] = json!(pasted);
    absorbed["reason"] = json!("absorbed_mid_turn");
    let mut enqueue = queue("enqueue");
    enqueue["content"] = json!(pasted);
    let mut transcript = std::fs::File::create(&source.transcript).unwrap();
    for row in [
        queue("enqueue"),
        queue("dequeue"),
        user("slot-turn", "slot turn"),
    ] {
        writeln!(transcript, "{row}").unwrap();
    }
    old.history
        .note_native_any_key(namespace, &old.ticket)
        .unwrap();
    native_prepare::BootInputs::prepare_off_worker(root.clone(), 2)
        .await
        .unwrap()
        .restore(&shared)
        .await
        .unwrap();
    let mailbox = shared.mailbox(channel);
    let pending = discord::queue_persistence_context(&shared, &ProviderKind::Claude, channel);
    mailbox.v2_ensure_channel(&pending, channel).await.unwrap();
    let baseline = probe::owner_wakes(channel);
    let completion = probe::KickoffCompletion::install(channel);
    discord::spawn_turn_completion_idle_queue_listener(shared.clone(), ProviderKind::Claude);
    completion.listener_ready(Duration::from_secs(10)).await;
    assert_eq!(probe::owner_wakes(channel), baseline);
    let mut capture = SupplyCapture::new(&old, &root.join("writer"), true);
    capture.poll(&shared).await;
    for row in [
        enqueue,
        absorbed,
        json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
            "type":"queued_command", "prompt":pasted, "commandMode":"prompt",
            "origin":{"kind":"human"}
        }}),
        answer("own-answer", "the absorbed answer"),
        close.clone(),
    ] {
        writeln!(transcript, "{row}").unwrap();
    }

    let message = 1_430_000_000_009_054_404;
    let body = "새 턴 입력";
    let key = json!({"identity":{"primary":message,"sources":[{"message_id":message,"queued_generation":1}]},
        "attempt":{"nonce":format!("attempt-{message}"),"provider":"claude","target":target("incarnation-1"),
            "source":{"kind":"existing","session_id":"native","transcript":source.transcript,
                "file":source.file,"offset":0}}});
    let input = json!({"identity":key["identity"],"attempt":key["attempt"],
        "original":{"author_id":7},"payload":{"frame":body}});
    old.history.prepare(namespace, &input).unwrap();
    let ticket = Ticket {
        key: key.clone(),
        channel_id: channel.get(),
        source: Some(old.history.source(namespace, &key).unwrap()),
        extra: Default::default(),
        owning_episode: Some(Episode {
            user_message_id: message,
            turn_nonce: format!("episode-{message}"),
            generation: 2,
            extra: Default::default(),
        }),
    };
    old.history.prepare_native(namespace, &ticket).unwrap();
    let next = Fixture {
        history: old.history.clone(),
        ticket,
        input,
    };
    let http = &shared.http.cached_serenity_ctx.get().unwrap().http;
    let register = async |f: &Fixture, bot: &Arc<SharedData>| {
        let (key, actor) = b2b_active(f, bot).await;
        let target = poise::serenity_prelude::MessageId::new(key.user_msg_id);
        let start = discord::turn_view_reconciler::note_intake_turn_started_current;
        assert!(
            start(
                bot,
                http,
                key.channel_id,
                target,
                "native_input_turn_started"
            )
            .await
        );
        b2b_row(f);
        supply_register(f, bot, key, Some(actor.clone())).await;
        (key, actor)
    };
    let (_, actor) = register(&next, &shared).await;
    capture.poll(&shared).await;
    writeln!(transcript, "{}", user("next-turn", body)).unwrap();
    capture.poll(&shared).await;
    assert!(shared.turn_finalizer.native_boot_ready(channel).await);
    assert!(
        next.history
            .native_settlement(namespace, &next.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    let original = serde_json::from_value(json!({
        "author_id":7, "message_id":message+1, "channel_id":CHANNEL,
        "queued_generation":2, "source_message_ids":[message+1], "text":ORIGINAL
    }))
    .unwrap();
    let admitted = admission::AdmissionTicket::new();
    assert_eq!(
        admission::admit(&mailbox, &original, admitted.clone()).await,
        admission::Admission::Accepted(admitted.clone())
    );
    assert_eq!(probe::owner_wakes(channel), baseline);
    assert!(rig.sends().is_empty());
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    for row in [answer("next-answer", "the next answer"), close] {
        writeln!(transcript, "{row}").unwrap();
    }
    for _ in 0..4 {
        capture.poll(&shared).await;
    }

    let old_settled = old
        .history
        .native_settlement(namespace, &old.ticket)
        .unwrap();
    let settled = next
        .history
        .native_settlement(namespace, &next.ticket)
        .unwrap();
    let arrival = tokio::time::timeout(WAIT_CAP, entered).await;
    let sent = rig.sends();
    assert_eq!(
        sent.len(),
        2,
        "B's QueueEligible listener must deliver C through Herdr: {sent:?}"
    );
    assert_eq!(
        sent[0]["text"].as_str().unwrap().matches(ORIGINAL).count(),
        1
    );
    assert!(sent[0]["keys"].as_array().is_none_or(Vec::is_empty));
    assert_eq!(sent[1]["keys"], json!(["enter"]));
    assert!(sent[1]["text"].as_str().is_none_or(str::is_empty));
    arrival.unwrap().unwrap();
    completion.processed(1, WAIT_CAP).await;
    assert!(probe::owner_wakes(channel) > baseline);
    assert_eq!(completion.started_requests(), 0);
    poll_within(
        async || {
            let state = admission::exact_turn(&mailbox, &admitted, &original).await?;
            (state.settled() && !discord::queue_io::input_owner::drive::running_for_test(CHANNEL))
                .then_some(())
                .ok_or_else(|| format!("C: {state:?}"))
        },
        WAIT_CAP,
        "C leaves the durable queue",
    )
    .await
    .unwrap();
    let checks = |bot: &SharedData, id| {
        bot.turn_view_reconciler
            .ops()
            .iter()
            .filter(|op| op.add && op.emoji == '✅' && op.target.message_id.get() == id)
            .count()
    };
    let old_outcome = old_settled
        .outcome
        .expect("the old receipt beside the NotSent sibling is accepted");
    assert_eq!(old_outcome.disposition, Disposition::Executed);
    assert_eq!(
        old_outcome.extra["native_proof"]["membership_row"],
        "own-command"
    );
    let outcome = settled
        .outcome
        .expect("the next turn completes behind the old receipt");
    assert_eq!(outcome.disposition, Disposition::Executed);
    assert!(settled.cleanup_complete);
    assert!(old_settled.cleanup_complete);
    assert!(
        old.history
            .native_settlement(namespace, &sibling.ticket)
            .unwrap()
            .not_sent()
    );
    assert_eq!(checks(&shared, message), 1);
    assert_eq!(checks(&shared, channel.get() + 1), 0);
    let event = events.try_recv().unwrap();
    assert!(event.queue_is_eligible() && event.turn_id == Some(message));
    let terminal = sqlx::query_scalar::<_, Option<String>>(
        "SELECT terminal_outcome FROM turns WHERE turn_id=$1",
    )
    .bind(format!("discord:{CHANNEL}:{message}"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(terminal.as_deref(), Some("completed"));
    let snapshot = mailbox.snapshot().await;
    assert_ne!(snapshot.active_turn_nonce.as_deref(), actor.turn_nonce());
    if let Some(token) = snapshot.cancel_token {
        assert!(!Arc::ptr_eq(&actor, &token));
        assert_ne!(token.turn_nonce(), actor.turn_nonce());
        assert_eq!(snapshot.active_user_message_id.unwrap().get(), message + 1);
    }
    let inflight = discord::inflight::load_inflight_state_read_only_result;
    if let Some(row) = inflight(&ProviderKind::Claude, CHANNEL).unwrap() {
        assert_eq!(row.user_msg_id, message + 1);
        assert_ne!(row.turn_nonce.as_deref(), actor.turn_nonce());
    }
    let (file, ns) = crate::services::turn_orchestrator::v2_queue(&pending, channel).unwrap();
    mailbox.v2_adopt(file, ns).await.unwrap();
    capture.poll(&shared).await;
    let mut replay = SupplyCapture::new(&old, &root.join("writer-reloaded"), true);
    replay.poll(&shared).await;
    assert!(
        admission::exact_turn(&mailbox, &admitted, &original)
            .await
            .unwrap()
            .settled()
    );
    assert_eq!(rig.sends(), sent);
    assert_eq!(checks(&shared, message), 1);
    while let Ok(event) = events.try_recv() {
        assert_ne!(event.turn_id, Some(message));
    }
    writer.stop_and_join().await.unwrap();
    let cancelled = b2b_shared(Some(pool.clone()));
    let f = Fixture::at_message(
        root.join("cancel.json"),
        CHANNEL + 10,
        message + 2,
        true,
        target("incarnation-1"),
    );
    let (key, _) = register(&f, &cancelled).await;
    let result = cancelled
        .turn_finalizer
        .submit_terminal(
            key,
            ProviderKind::Claude,
            TerminalEvent::Cancel,
            FinalizeContext::host_terminated(),
            cancelled.clone(),
        )
        .await;
    assert!(matches!(result, FinalizeOutcome::Finalized { .. }));
    let cancel = poll_within(
        async || {
            let state = f.history.native_settlement(namespace, &f.ticket).unwrap();
            state
                .cleanup_complete
                .then_some(state)
                .ok_or_else(|| "Cancel cleanup pending".to_string())
        },
        WAIT_CAP,
        "independent Cancel",
    )
    .await
    .unwrap();
    assert_eq!(cancel.outcome.unwrap().disposition, Disposition::Cancelled);
    assert_eq!(checks(&cancelled, key.user_msg_id), 0);
    server.abort();
    pool.close().await;
    db.drop().await;
}
