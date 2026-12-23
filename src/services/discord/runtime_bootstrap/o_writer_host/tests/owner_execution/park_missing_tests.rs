use super::*;
use crate::services::tui_o::channel_policy::Adoption;
use crate::services::tui_o::shadow::{
    CaptureOutcome, CaptureSource, SourceId, capture::SourceCapture,
};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::store::{InitSource, Initialized, OEra, OStore, StoreConfig};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[path = "park_reply_tests.rs"]
mod park_reply_tests;

#[path = "missing_halt_tests.rs"]
mod missing_halt_tests;

#[cfg(target_os = "linux")]
#[path = "../../../../herdr_terminate/missing_marker_turn_tests.rs"]
mod missing_marker_turn_tests;

#[tokio::test(flavor = "current_thread")]
async fn presence_census_separates_supervisor_missing_publication_and_mirror_pg() {
    use crate::logging::pg_census::{path, test_access::statement_census};
    use crate::services::discord::host_defer_gate::{
        mirror_evict_admitted, with_mirror_timeout_summary,
    };
    use crate::services::discord::make_shared_data_for_tests_with_storage as make;
    use crate::services::discord::turn_presence::activity::{
        reading_now, unbound::live::fixture_tests::Rig,
    };
    use crate::services::discord::turn_presence::supervisor::tests::LiveSupervisor;
    use tracing::Instrument as _;

    let channel = 69_189_291;
    let rig = Rig::new_on(make, channel, true, false).await;
    let _pane = crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("TMUX");
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(channel);
    use crate::logging::pg_census::test_access::acquire_census;
    use crate::services::discord::pg_wakeup::{Topic, subscribe};
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let worker = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, channel);
    let measured = sqlx::postgres::PgPoolOptions::new()
        .acquire_time_level(log::LevelFilter::Debug)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let mut wake = subscribe(&measured, Topic::PresenceUnbound);
    tokio::time::timeout(Duration::from_secs(5), wake.changed())
        .await
        .unwrap();
    let shared = make(Some(measured));
    let server = gateway_context(&shared, channel).await;
    let io = test_host::over(shared, Duration::ZERO, None);
    let reading = reading_now(&rig.shared, &ProviderKind::Claude, rig.channel).await;
    let (dispatch, count) = statement_census();
    let capture = tracing::dispatcher::set_default(&dispatch);
    let publish = reading
        .publish_if_current(|| ())
        .instrument(path("turn_presence.unbound"));
    assert!(publish.await.is_some());
    assert!(count("turn_presence.publish.revalidate") > 0);
    assert_eq!(count("turn_presence.supervisor"), 0);
    assert_eq!(count("turn_presence.missing"), 0);

    worker.tick().await;
    let supervisor = count("turn_presence.supervisor");
    assert!(supervisor > 0);
    assert_eq!(count("turn_presence.missing"), 0);
    let published = count("turn_presence.publish.revalidate");
    let producer = host::test_io::read_missing_producer(&io, channel, ShadowProvider::Claude).await;
    assert!(producer.is_some());
    assert!(count("turn_presence.missing") > 0);
    assert!(count("turn_presence.publish.revalidate") > published);
    assert_eq!(count("turn_presence.supervisor"), supervisor);
    assert_eq!(count("turn_presence.read"), 0);
    assert_eq!(count("turn_presence.unbound"), 0);
    assert_eq!(count("turn_presence.publish"), 0);
    drop(capture);

    let source = missing_halt_tests::transcript(rig.root.path(), "lost.jsonl");
    std::fs::remove_file(&source.path).unwrap();
    let (acquisitions, reads) = acquire_census();
    let parked = host::test_io::wait_for_missing_evidence(&io, channel, rig.root.path(), &source);
    let mut parked = std::pin::pin!(parked);
    let capture = tracing::dispatcher::set_default(&acquisitions);
    let window = Duration::from_millis(1500);
    let missing = || reads("turn_presence.missing");
    assert!(tokio::time::timeout(window, &mut parked).await.is_err());
    let warm = missing();
    assert!(warm > 0);
    assert!(tokio::time::timeout(window, &mut parked).await.is_err());
    assert_eq!(missing() - warm, 0);
    sqlx::query(
        "INSERT INTO sessions (session_key,channel_id,status) VALUES ('parked', $1, 'turn_active')",
    )
    .bind((channel + 1).to_string())
    .execute(pool)
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), wake.changed())
        .await
        .unwrap();
    assert!(tokio::time::timeout(window, &mut parked).await.is_err());
    let notified = missing();
    assert!(notified > warm);
    tokio::time::pause();
    tokio::time::advance(crate::services::discord::pg_wakeup::FALLBACK).await;
    tokio::time::resume();
    assert!(tokio::time::timeout(window, &mut parked).await.is_err());
    assert!(missing() > notified);
    let next = missing_halt_tests::transcript(rig.root.path(), "next.jsonl");
    missing_halt_tests::bind(rig.root.path(), channel, &rig.name(), 1, None, &next);
    tokio::time::timeout(window, &mut parked).await.unwrap();
    drop(capture);
    server.abort();

    let shared = rig.shared.clone();
    let name = rig.name();
    tokio::task::spawn_blocking(move || {
        let _capture = tracing::dispatcher::set_default(&dispatch);
        with_mirror_timeout_summary(&ProviderKind::Claude, || {
            mirror_evict_admitted(&shared, &ProviderKind::Claude, &name, Some(channel));
        });
    })
    .await
    .unwrap();
    assert!(count("host_defer.mirror.rehydrate") > 0);
    assert_eq!(count("host_defer.mirror"), 0);
    assert_eq!(count("turn_presence.rehydrate"), 0);
}

fn retained_bytes(root: &Path, channel: u64, source: &SourceId) -> BTreeMap<PathBuf, String> {
    let channel = root.join("o_store").join(channel.to_string());
    let key = source_key(source);
    let mut bytes = BTreeMap::new();
    for dir in ["cursor", "spool"] {
        for entry in std::fs::read_dir(channel.join(dir)).unwrap() {
            let path = entry.unwrap().path();
            if path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(&key)
            {
                bytes.insert(
                    path.clone(),
                    hex::encode(Sha256::digest(std::fs::read(path).unwrap())),
                );
            }
        }
    }
    bytes
}

fn missing_store(root: &Path, channel: u64) -> (OStore, OEra, SourceId) {
    missing_store_with(root, channel, |_| {})
}

fn missing_store_with(
    root: &Path,
    channel: u64,
    before_unlink: impl FnOnce(&Path),
) -> (OStore, OEra, SourceId) {
    let path = root.join("old.jsonl");
    std::fs::write(&path, b"{}\n{}\n").unwrap();
    let source = crate::services::tui_o::shadow::binding_reader::source_id_for(
        &uuid::Uuid::new_v4().to_string(),
        &path,
    )
    .unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
        .unwrap()
        .unwrap();
    let era = store
        .begin_fixture_era(&[channel], chrono::Utc::now(), |channel| {
            Ok(Initialized {
                initial_binding_seq: None,
                policy_parent: None,
                channel,
                sources: vec![InitSource {
                    source_id: source.clone(),
                    delivery_start: 0,
                    prefix_hash: hex::encode(Sha256::digest(b"")),
                }],
                initial_anchor: 100,
                build_digest: "missing-source-fixture".into(),
                at: chrono::Utc::now(),
            })
        })
        .unwrap();
    let mut channel_store = store.open_channel(&era, channel).unwrap().unwrap();
    channel_store.set_binding_checkpoint(0).unwrap();
    channel_store.set_segment_max_for_tests(1);
    let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
    for _ in 0..2 {
        let CaptureOutcome::Batch(batch) = capture.poll(3) else {
            panic!("capture batch")
        };
        assert_eq!(batch.records.len(), 1);
        channel_store
            .append_spool(&batch, &capture.prefix_hash())
            .unwrap();
    }
    assert_eq!(channel_store.retained_segments(&source), 2);
    assert!(!channel_store.cursor(&source).unwrap().retired);
    drop(channel_store);
    before_unlink(&path);
    std::fs::remove_file(path).unwrap();
    (store, era, source)
}

async fn accepts(channel: u64) {
    let result = tokio::time::timeout(Duration::from_secs(12), async {
        while !host::channel_accepts(channel) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        result.is_ok(),
        "missing source must park without stopping its host: hosted={:?} ready={} health={:?}",
        host::process_readiness().hosted_by(channel),
        host::process_readiness().is_ready(channel),
        crate::services::tui_o::alarm::health_reasons()
    );
}

async fn scenario(cleanup_first: bool, superseded_first: bool, dormant: bool) {
    let root = crate::config::TestRuntimeRootGuard::new();
    let _binding =
        crate::services::discord::turn_presence::activity::tests::BindingRoot::enter(root.path());
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let _namespace = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "TMUX_TMPDIR",
        &root.path().canonicalize().unwrap(),
    );
    // A tmux client prefers `TMUX` over `TMUX_TMPDIR`, so an inherited pane would expose the
    // operator's sessions to the producer-absence probe and keep a missing source from parking.
    let _pane = crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("TMUX");
    let channel = 78_450_001
        + u64::from(cleanup_first)
        + 2 * u64::from(superseded_first)
        + 100 * u64::from(dormant);
    let name = format!("park-missing-{channel}");
    let _hosts = crate::config::session_hosts::force_for_test(Some("mac-a"), &[]);
    let config: crate::config::Config = serde_json::from_value(json!({"server":{},
        "cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
        "agents":[{"id":"park-agent","name":"fixture","provider":"claude",
            "channels":{"claude":{"id":channel.to_string(),"name":name,"runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[channel], "dormant_channels": if dormant { vec![channel] } else { vec![] }}}})).unwrap();
    crate::config_live_reload::install(config.clone());
    let _selected = cutover::test_override::force_boot(
        BootChannels::validate(&config)
            .unwrap()
            .adopted(Adoption::Committed),
    );
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(channel);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, channel, "gateway").await;
    crate::services::discord::host_defer_gate::tests::map_channel(
        &shared,
        serenity::ChannelId::new(channel),
        &name,
    )
    .await;
    let server = gateway_context(&shared, channel).await;
    let _rest = crate::services::discord::shared_state::test_rest::install(
        shared.http.cached_serenity_ctx.get().unwrap().http.clone(),
    );
    let (store, era, source) = missing_store(root.path(), channel);
    crate::services::tui_o::channel_policy::install(&config).unwrap();
    let original = retained_bytes(root.path(), channel, &source);
    let gate = crate::services::tui_o::ownership::gate("claude");
    gate.acquired();
    if superseded_first {
        super::super::super::fence_tests::supersede_producer_once_for_tests(channel);
    }
    let tui_o = TuiOConfig::default();
    let refresh = || {
        super::super::super::super::owner_cleanup::refresh_writers(
            &shared,
            &ProviderKind::Claude,
            Some(&tui_o),
        )
    };
    if cleanup_first {
        refresh().await;
    } else {
        spawn(&shared, &ProviderKind::Claude, Some(&tui_o), true);
    }
    accepts(channel).await;
    let readiness = host::process_readiness();
    let generation = readiness.hosted_by(channel).unwrap();
    for _ in 0..5 {
        refresh().await;
        let debt = readiness
            .undelivered_after(channel, Duration::from_secs(5))
            .await
            .expect("a parked source must retain a polling actor and a readable owed view");
        assert_eq!(
            (debt.owed, debt.prepared, debt.unsealed, debt.uncaptured),
            (0, 0, 0, 0)
        );
        assert_eq!(
            readiness.hosted_by(channel),
            Some(generation),
            "refresh must retain the first host generation"
        );
        assert!(host::channel_accepts(channel));
        assert_eq!(
            for_input_placement("claude", channel).await,
            IntakeRoute::Gateway
        );
    }
    assert!(
        !crate::services::tui_o::alarm::health_reasons()
            .contains(&format!("tui_o:halted:{channel}"))
    );
    assert_eq!(retained_bytes(root.path(), channel, &source), original);
    let restored = store.open_channel(&era, channel).unwrap().unwrap();
    assert!(!restored.cursor(&source).unwrap().retired);
    assert_eq!(restored.retained_segments(&source), 2);
    assert!(restored.cleanup_witness(&source).unwrap().is_none());
    assert!(restored.rotation().unwrap().successors.is_empty());
    if let Some(view) = cutover::boot_snapshot().unwrap().execution(channel) {
        view.permit.unwrap().gate().close();
    }
    gate.lost();
    server.abort();
    pool.close().await;
}

fn isolated_scenario(test: &str, scenario: usize, failures: &mut usize) -> bool {
    const CASE: &str = "ADK_PARK_SCENARIO";
    if let Ok(selected) = std::env::var(CASE) {
        return selected == scenario.to_string();
    }
    let qualified = test
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(test);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", qualified, "--nocapture"])
        .env(CASE, scenario.to_string())
        .output();
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            *failures += 1;
            eprintln!("PARK_SCENARIO test={test} scenario={scenario} spawn_failed={error}");
            return false;
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let passed = output.status.success() && stdout.contains("1 passed; 0 failed; 0 ignored;");
    eprintln!(
        "PARK_SCENARIO test={test} scenario={scenario} status={} passed={passed}\n{stdout}\n{stderr}",
        output.status
    );
    if !passed {
        *failures += 1;
    }
    false
}

#[tokio::test(flavor = "current_thread")]
async fn owner_cleanup_parks_missing_source_of_sessionless_channel_gateway_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_cleanup_parks_missing_source_of_sessionless_channel_gateway_pg"
    )) {
        return;
    }
    eprintln!("PARK_CASE_MAP 0=gateway.initial 1=gateway.cleanup");
    let mut failures = 0;
    for (index, cleanup_first) in [false, true].into_iter().enumerate() {
        if isolated_scenario(
            concat!(
                module_path!(),
                "::owner_cleanup_parks_missing_source_of_sessionless_channel_gateway_pg"
            ),
            index,
            &mut failures,
        ) {
            scenario(cleanup_first, false, false).await;
        }
    }
    assert_eq!(failures, 0, "all gateway subcases must pass");
}

#[tokio::test(flavor = "current_thread")]
async fn presence_superseded_first_sample_then_absent_parks_in_first_host_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::presence_superseded_first_sample_then_absent_parks_in_first_host_pg"
    )) {
        return;
    }
    scenario(false, true, false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn owner_cleanup_reader_config_parks_missing_source_without_cleanup_evidence_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_cleanup_reader_config_parks_missing_source_without_cleanup_evidence_pg"
    )) {
        return;
    }
    scenario(true, false, true).await;
}

#[cfg(unix)]
async fn fresh_input_after_halt(explicit_clear: bool) {
    use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
    use crate::services::codex::CodexSourceMode;
    use crate::services::codex_tui::canary::CANARY_CHANNEL;
    use crate::services::discord::commands::control::codex_clear_relaunch_tests::{
        CanaryFixture, NEW_NATIVE_ID, absent_launch_tests::auxiliary_tests as launch,
        settled_owner_observation,
    };
    use crate::services::discord::router::{IntakeDeps, admit_text_intake};
    use crate::services::discord::runtime_bootstrap::o_writer_host::fence_tests::b1b_fresh_launch_tests;
    use crate::services::discord::turn_presence::activity::{self, Activity};
    use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
    use crate::services::tui_o::shadow::{UnitKey, UnitKind};
    use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use missing_halt_tests::{Log, until};

    let channel = CANARY_CHANNEL;
    let provider = ProviderKind::Codex;
    let reply = "fresh reply after the writer stopped";
    let cases: &[(bool, bool)] = if explicit_clear {
        &[(false, false)]
    } else {
        &[(false, false), (true, false), (false, true)]
    };
    for &(rehalt, unknown_post) in cases {
        let mut fixture = CanaryFixture::build_with_host(
            0,
            CodexSourceMode::Verified,
            Some("b1-absent-test-host"),
        )
        .await;
        let api = launch::recorder(&mut fixture).await;
        let _hook = crate::services::claude_tui::hook_server::publish_hook_endpoint(format!(
            "http://127.0.0.1:{}",
            api.port
        ));
        let _cli = fixture.cold_cli();
        let _routing = fixture.scoped_test_env("ADK_INTAKE_ROUTING_MODE", "disabled".as_ref());
        let channels = serde_json::to_string(&[(channel, CodexTui)]).unwrap();
        let _env = fixture.scoped_test_env(cutover::test_override::CHANNELS_ENV, channels.as_ref());
        let _selected = cutover::test_override::force_channels(&[(channel, CodexTui)]);
        let root = fixture.root.path();
        let old_source = fixture.old_source.clone();
        let old = &old_source;
        let bytes = std::fs::read(&old.path).unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
            .unwrap()
            .unwrap();
        let era = store
            .begin_fixture_era(&[channel], chrono::Utc::now(), |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    policy_parent: None,
                    channel,
                    sources: vec![InitSource {
                        source_id: old.clone(),
                        delivery_start: bytes.len() as u64,
                        prefix_hash: hex::encode(Sha256::digest(&bytes)),
                    }],
                    initial_anchor: 0,
                    build_digest: "missing-halt-fresh-input".into(),
                    at: chrono::Utc::now(),
                })
            })
            .unwrap();
        let mut initial = store.open_channel(&era, channel).unwrap().unwrap();
        let mut rotation = initial.rotation().unwrap();
        rotation.links.insert(
            source_key(old),
            crate::services::tui_o::store::rotation::SourceLink {
                source: old.clone(),
                seq: 1,
                parent: None,
                committed_at: fixture.context.created_at,
                boundary: crate::services::tui_o::store::rotation::Boundary::Owed {
                    from: bytes.len() as u64,
                },
                hot_candidate: None,
            },
        );
        initial.write_rotation(&rotation).unwrap();
        initial.set_binding_checkpoint(1).unwrap();
        initial
            .append_ledger(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                serial: 0,
                unit_key: UnitKey {
                    channel_id: channel,
                    provider: ShadowProvider::Codex,
                    native_key: "previous-answer".into(),
                    kind: UnitKind::Body,
                },
                piece_index: 0,
                payload: "previous answer from the ledger".into(),
                anchor_id: 0,
                epoch: 1,
                reply_to: None,
                notice_origin: None,
                nonce: None,
                local_retry: None,
            })
            .unwrap();
        if !unknown_post {
            initial
                .append_ledger(LedgerEntry::Posted {
                    serial: 0,
                    msg_id: 9000,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                })
                .unwrap();
        }
        drop(initial);

        let log = Log::default();
        let fresh_path = old
            .path
            .with_file_name(format!("rollout-{NEW_NATIVE_ID}.jsonl"));
        let held_old = root.join("held-old.jsonl");
        let held_fresh = root.join("held-fresh.jsonl");
        let paths = [
            (old.path.clone(), held_old.clone()),
            (fresh_path.clone(), held_fresh.clone()),
        ];
        let mut losses = paths.into_iter().take(if rehalt { 2 } else { 1 });
        let evidence_checked = Arc::new(tokio::sync::Notify::new());
        let checked = evidence_checked.clone();
        log.on_step(move |line| {
            // Unlink after the verified identity check, before the actor opens the transcript.
            if line.contains("stage=\"resume\" status=\"start\"")
                && let Some((path, held)) = losses.next()
            {
                std::fs::rename(path, held).unwrap();
            }
            if explicit_clear
                && (line.contains("missing-source retry remains parked")
                    || line.contains("missing-source evidence changed; recovering"))
            {
                checked.notify_waiters();
            }
        });
        let _tracing = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_max_level(if explicit_clear {
                    tracing::Level::TRACE
                } else {
                    tracing::Level::INFO
                })
                .with_writer(log.clone())
                .finish(),
        );
        let discord = Discord::new().await;
        let config = TuiOConfig {
            alert_channel_id: rehalt.then_some(channel + 1),
            ..TuiOConfig::default()
        };
        let _producer = (!explicit_clear).then(|| {
            super::super::super::fence_tests::force_producer_non_absent_for_tests(channel)
        });
        let shared = Arc::clone(&fixture.shared);
        let prep = || {
            parts_with_rest(
                &shared,
                &provider,
                Some(&config),
                Some(discord.http.clone()),
            )
        };
        let gate = crate::services::tui_o::ownership::gate("codex");
        gate.acquired();
        let start =
            || host::start_managed(ShadowProvider::Codex, true, cutover::boot_ownership(), prep);
        let mut handles = start();
        let handle = handles
            .pop()
            .expect("the selected channel must host a writer");
        let readiness = host::process_readiness();
        let generation = handle.generation();
        until(|| log.count("writer actor stopped") == 1).await;
        assert!(!host::channel_accepts(channel));
        let first_actor = readiness.submission(channel).unwrap();
        let assert_waiting_for_binding = || {
            assert!(
                !host::channel_accepts(channel)
                    && readiness
                        .submission(channel)
                        .is_some_and(|actor| first_actor.same_run(&actor))
                    && log.count("missing-source evidence changed; recovering") == 0
                    && log.count("stage=\"hosted\" status=\"start\"") == 1,
                "the missing writer spent its retry before the successor bound a source\n{}",
                log.contents()
            );
        };
        if explicit_clear {
            let discord_channel = serenity::ChannelId::new(channel);
            await_within(
                crate::services::discord::commands::control::clear_channel_session_state(
                    &api.http,
                    &fixture.shared,
                    &provider,
                    discord_channel,
                    "!clear",
                ),
                WAIT_CAP,
            )
            .await
            .unwrap();
            let absent = settled_owner_observation(
                "missing writer after !clear",
                || activity::activity_now(&fixture.shared, &provider, discord_channel),
                |sample| sample.reason == "superseded",
            )
            .await;
            assert_eq!(
                (absent.activity, absent.reason),
                (Activity::Idle, "no_session")
            );
            assert_waiting_for_binding();
            await_within(evidence_checked.notified(), WAIT_CAP).await;
            assert_waiting_for_binding();
        } else {
            launch::target_missing(&fixture, true);
        }
        let deps = IntakeDeps {
            http: &api.http,
            cache: None,
            ctx_for_chained_dispatch: None,
            shared: &fixture.shared,
            token: "e51-isolated-test-bot",
        };
        let input = b1b_fresh_launch_tests::input();
        // An owned stopped writer may admit only a verified fresh start; loss still blocks it.
        gate.lost();
        assert!(matches!(
            intake_route::for_input_placement("codex", channel).await,
            IntakeRoute::Hold(_)
        ));
        gate.acquired();
        let admission = admit_text_intake(&deps, &input).await;

        if unknown_post {
            assert!(!admission.is_local_for_tests(), "{admission:?}");
            std::fs::rename(&held_old, &old.path).unwrap();
        } else {
            assert!(
                admission.is_local_for_tests(),
                "stopped writer blocked fresh start: {admission:?}"
            );
            launch::restore_instructions(
                &mut fixture,
                vec![launch::instruction(channel + 101, launch::Q1)],
            )
            .await;
            assert!(
                await_within(launch::kickoff(&fixture, &api), WAIT_CAP).await,
                "fresh queued turn did not start\ntmux: {:?}\n{}",
                fixture.fake.take_calls(),
                log.contents()
            );
            let turn = fixture.turn_failure_guard().await;
            let token = fixture
                .shared
                .mailbox(serenity::ChannelId::new(channel))
                .snapshot()
                .await
                .cancel_token
                .unwrap();
            let fresh =
                launch::wait_context_after(&fixture, &fixture.context.execution_nonce).await;
            assert_eq!(fresh.launch_mode, "fresh");
            if explicit_clear {
                // Let the writer evaluate the live pane before sending its SessionStart hook.
                assert_waiting_for_binding();
                await_within(evidence_checked.notified(), WAIT_CAP).await;
                assert_waiting_for_binding();
            }
            let path = launch::publish_named_source(&fixture, &fresh, NEW_NATIVE_ID);
            if rehalt {
                until(|| log.count("writer actor stopped") == 2).await;
                std::fs::rename(&held_fresh, &fresh_path).unwrap();
            }
            b1b_fresh_launch_tests::terminal(&path, "new-clear-turn", reply);
            if !rehalt {
                until(|| {
                    discord.posts.lock().unwrap().iter().any(|post| {
                        post["content"]
                            .as_str()
                            .is_some_and(|body| body.contains(reply))
                    })
                })
                .await;
                assert!(host::channel_accepts(channel));
                assert!(!first_actor.same_run(&readiness.submission(channel).unwrap()));
                launch::wait_completion(&token).await;
                turn.finish();
            } else {
                drop(turn);
                launch::wait_idle(&fixture).await;
            }
        }

        if rehalt || unknown_post {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(5)).await;
            tokio::time::resume();
            assert!(!host::channel_accepts(channel));
            if rehalt {
                assert_eq!(host::initial_fresh_refusal(channel), Some("actor_closed"));
            }
        } else {
            assert!(
                !crate::services::tui_o::alarm::health_reasons()
                    .contains(&format!("tui_o:halted:{channel}"))
            );
        }
        assert_eq!(readiness.hosted_by(channel), Some(generation));
        assert!(start().is_empty());
        await_within(handle.stop_and_join(), WAIT_CAP)
            .await
            .unwrap();
        gate.lost();

        let recovered = store.open_channel(&era, channel).unwrap().unwrap();
        {
            let posts = discord.posts.lock().unwrap();
            let matching = |text: &str| {
                posts
                    .iter()
                    .filter(|post| {
                        post["content"]
                            .as_str()
                            .is_some_and(|body| body.contains(text))
                    })
                    .count()
            };
            assert_eq!(matching("previous answer from the ledger"), 0);
            assert_eq!(matching(reply), usize::from(!rehalt && !unknown_post));
            assert_eq!(
                log.count("stage=\"hosted\" status=\"start\""),
                if unknown_post { 1 } else { 2 }
            );
            if unknown_post {
                assert!(posts.is_empty());
                assert_eq!(recovered.ledger().unresolved().unwrap().0, 0);
            } else {
                assert_eq!(
                    recovered.ledger().piece(0).unwrap().outcome,
                    Some(PieceOutcome::Posted(9000))
                );
            }
        }
        if rehalt {
            let pool = fixture.shared.pg_pool.as_ref().unwrap();
            let target = format!("channel:{}", channel + 1);
            await_within(async {
                loop {
                    let count: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM message_outbox WHERE source = 'tui_o_alarm' AND target = $1 AND content LIKE '[tui_o] halted on channel %'"
                    ).bind(&target).fetch_one(pool)
                        .await.unwrap();
                    if count > 0 {
                        assert_eq!(count, 1, "one operator notice through the failed retry");
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }, WAIT_CAP).await;
        }
        eprintln!("MISSING_HALT_FRESH_CASE rehalt={rehalt} unknown_post={unknown_post} PG=real");
    }
}
