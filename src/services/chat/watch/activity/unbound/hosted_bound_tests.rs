use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState, test_support::record,
};
use crate::domain::provider::ProviderKind;
use crate::services::chat::adk_session;
use crate::services::chat::watch::activity::tests::{log_turn_source, settled_reason};
use crate::services::chat::watch::activity::unbound::live::fixture_tests::Rig;
use crate::services::chat::watch::activity::unbound::live::marker_path;
use crate::services::chat::watch::activity::{Activity, reading_now};
use crate::services::chat::watch::supervisor::tests::NoticeProbe;
use crate::services::session_host::{
    registry::session_core_rig_tests::{FakeCore, boot_config},
    surface_policy::{ForcedRelation, Relation, force_relation_for_test},
};
use crate::services::tui_prompt_dedupe::{admit_hosted_execution, withhold_hosted_execution};
use crate::services::turn_orchestrator::Intervention;
use crate::services::turn_orchestrator::test_support::admit_v2_fixture;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

type OscThread = (
    crate::services::tui_o::turn_mode::TestConfirmation,
    crate::config::session_hosts::ForcedSessionHosts,
    ForcedRelation,
);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Admitted,
    Open,
    Withheld,
    Pending,
    OtherNode,
    OtherExecutionNode,
    OtherNonce,
    Retired,
    Missing,
}

fn queued(id: u64) -> Intervention {
    use crate::services::turn_orchestrator::test_support::queue_input;
    Intervention {
        source_message_ids: Vec::new(),
        ..queue_input(id, 1, 1, format!("queued {id}"), std::time::Instant::now)
    }
}

async fn seed_row(rig: &Rig, name: &str, case: Case) {
    seed_row_with(rig, name, case, "restarted", |_| {}).await;
}

async fn seed_row_with(
    rig: &Rig,
    name: &str,
    case: Case,
    nonce: &str,
    change: impl FnOnce(&mut HostedExecution),
) {
    if case == Case::Missing {
        return;
    }
    let mut execution = hosted_record(rig, name, case, nonce);
    change(&mut execution);
    let key = adk_session::build_namespaced_session_key(
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        name,
    );
    crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_hashed(
        rig.shared.pg_pool.as_ref().unwrap(),
        &key,
        rig.channel.get(),
        &rig.shared.token_hash,
        Some(serde_json::to_value(execution).unwrap()),
    )
    .await;
}

fn hosted_record(rig: &Rig, name: &str, case: Case, nonce: &str) -> HostedExecution {
    let endpoint = crate::services::session_host::thread_host::reattach_route(rig.channel.get())
        .unwrap()
        .endpoint;
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: rig.shared.token_hash.clone(),
        channel_id: rig.channel.to_string(),
        logical_key: name.into(),
        owner_node: if case == Case::OtherNode {
            "other-node"
        } else {
            "test-node"
        }
        .into(),
        runtime_root: rig.root.path().display().to_string(),
    };
    let state = match case {
        Case::Pending => HostedState::Pending,
        Case::Retired => HostedState::Retired,
        _ => HostedState::Bound,
    };
    let mut execution = record(&owner, nonce, HostedState::Bound);
    execution.state = state;
    execution.location = Some(HostedLocation {
        host: "herdr_core".into(),
        execution_node: match case {
            Case::OtherExecutionNode => "other-node".into(),
            _ => endpoint.execution_node.clone(),
        },
        endpoint_config_key: endpoint.key.clone(),
        socket_addr: endpoint.socket_path.display().to_string(),
        named_session: endpoint.session_name.clone(),
        pane_id: "p-1".into(),
    });
    execution
}

fn unname(rig: &Rig, id: u64) {
    let yaml = format!(
        "server: {{}}\ncluster: {{instance_id: test-node}}\nagents:\n  - id: fixture\n    name: fixture\n    provider: claude\n    channels:\n      claude: {{id: '{id}', runtime: tui}}\n"
    );
    let mut config: crate::config::Config = serde_yaml::from_str(&yaml).unwrap();
    config.session_hosts =
        crate::config::session_hosts::with_boot(|boot| boot.unwrap().config().clone());
    crate::config_live_reload::install(config.clone());
    let path = crate::runtime_layout::config_file_path(rig.root.path());
    std::fs::write(path, serde_yaml::to_string(&config).unwrap()).unwrap();
}

async fn drained(id: u64, case: Case, named: bool) -> (&'static str, bool) {
    let rig = Rig::new_on(
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage,
        id,
        true,
        false,
    )
    .await
    .with_owner_wake_probe();
    let channel = rig.channel;
    rig.shared.core.lock().await.sessions.remove(&channel);
    let basis = if named { "s1e" } else { "unnamed" };
    if !named {
        unname(&rig, id);
    }
    let name = ProviderKind::Claude.build_tmux_session_name(&format!("{basis}-{id}"));
    seed_row(&rig, &name, case).await;
    match case {
        Case::Withheld => withhold_hosted_execution(&name, Some("restarted")),
        Case::OtherNonce => admit_hosted_execution(&name, "another-execution"),
        _ => admit_hosted_execution(&name, "restarted"),
    }
    let _turn = if matches!(case, Case::Retired | Case::Missing) {
        crate::services::tui_o::turn_mode::TestConfirmation::new(id)
    } else {
        let path = rig.root.path().join("parent.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(
            file,
            r#"{{"type":"user","uuid":"a","message":{{"content":"turn"}}}}"#
        )
        .unwrap();
        if case != Case::Open {
            writeln!(file, r#"{{"type":"system","subtype":"turn_duration"}}"#).unwrap();
        }
        let turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
        publish_restarted_source(id, &name, &path);
        turn
    };
    settle_and_take(&rig, case).await
}

fn publish_restarted_source(id: u64, name: &str, path: &std::path::Path) {
    log_turn_source(&ProviderKind::Claude, id, name, "restarted", path);
    crate::services::tui_prompt_dedupe::binding_events::forget_channel_for_tests(id);
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
        name,
        crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some("parent".into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_verified_parent_recovers_only_the_thread_own_admitted_execution_pg() {
    use crate::services::chat::recovery::session_reader::first_input_waits;
    use crate::services::session_host::thread_host;
    let id = 71_340_599;
    let rig = Rig::new_on(
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage,
        id,
        true,
        false,
    )
    .await;
    let name = rig.name();
    seed_row(&rig, &name, Case::Admitted).await;
    let parent = id + 1_000;
    let hosts =
        crate::config::session_hosts::force_for_test(Some("test-node"), &[(parent, "test-node")])
            .with_screen();
    let relation = force_relation_for_test(id, Relation::Child { parent });
    let path = rig.root.path().join("thread.jsonl");
    std::fs::write(&path, b"{}\n").unwrap();
    publish_restarted_source(id, &name, &path);
    admit_hosted_execution(&name, "restarted");
    let provider = ProviderKind::Claude;
    let admitted = async || {
        use crate::services::chat::watch::activity::{admitted_session, admitted_sessions};
        let one = admitted_session(&rig.shared, &provider, rig.channel).await;
        let many = admitted_sessions(&rig.shared, &provider, &[rig.channel]).await;
        assert_eq!(many.get(&rig.channel), one.as_ref());
        one
    };
    assert_eq!(
        thread_host::current_execution_cached(id),
        thread_host::Execution::Unknown
    );
    assert_eq!(admitted().await.as_deref(), Some(name.as_str()));
    assert!(!first_input_waits(&rig.shared, &provider, rig.channel).await);
    assert_eq!(admitted().await.as_deref(), Some(name.as_str()));
    crate::services::tui_prompt_dedupe::install_hosted_execution(&name, "other-execution");
    admit_hosted_execution(&name, "other-execution");
    assert_eq!(admitted().await, None);
    thread_host::record_judged(id, &crate::domain::provider::ProviderKind::Claude, None);
    drop(relation);
    drop(hosts);
}

async fn settle_and_take(rig: &Rig, label: impl std::fmt::Debug) -> (&'static str, bool) {
    let (provider, channel, id) = (ProviderKind::Claude, rig.channel, rig.channel.get());
    let reason = settled_reason(&rig.shared, &provider, id).await;
    let context = crate::services::chat::queue_persistence_context(&rig.shared, &provider, channel);
    let head = id + 1_000_000;
    let mailbox = rig.shared.mailbox(channel);
    for id in [head, head + 1] {
        admit_v2_fixture(&mailbox, channel, queued(id), &context)
            .await
            .unwrap();
    }
    let supervisor = crate::services::chat::watch::supervisor::tests::LiveSupervisor::new(
        rig.shared.clone(),
        provider,
        id,
    );
    supervisor.tick().await;
    let woke = supervisor.woken_head();
    assert!(
        woke.is_none_or(|woke| woke == head),
        "{label:?}: woke {woke:?}"
    );
    let ids: Vec<u64> = mailbox
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .unwrap()
                .snapshot
                .items
                .iter()
                .map(|item| item.message_id)
                .collect())
        })
        .await
        .unwrap();
    assert_eq!(ids, [head, head + 1], "{label:?}");
    (reason, woke.is_some())
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_hosted_channel_drains_only_an_admitted_bound_run_without_a_watcher_pg() {
    let cases = [
        (Case::Admitted, true, "closed", true),
        (Case::Open, true, "open", false),
        (Case::Withheld, true, "session_identity_unresolved", false),
        (Case::OtherNonce, true, "session_identity_unresolved", false),
        (Case::Pending, true, "session_identity_unresolved", false),
        (Case::OtherNode, true, "session_identity_unresolved", false),
        (
            Case::OtherExecutionNode,
            true,
            "session_identity_unresolved",
            false,
        ),
        (Case::Retired, true, "no_session", true),
        (Case::Missing, true, "no_session", true),
        (Case::Admitted, false, "closed", true),
        (Case::Open, false, "open", false),
        (Case::Withheld, false, "session_identity_unresolved", false),
    ];
    let mut wrong = Vec::new();
    for (index, (case, named, reason, taken)) in cases.into_iter().enumerate() {
        let observed = drained(71_340_100 + index as u64, case, named).await;
        if observed != (reason, taken) {
            wrong.push((case, named, observed));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

#[test]
fn the_next_quiet_supervisor_tick_sees_the_reconnected_run_without_input_pg() {
    use crate::services::chat::watch::supervisor::tests::LiveSupervisor;
    use tokio::time::Instant;

    let id = 71_340_598;
    let runtime = presence_runtime(id);
    runtime.block_on(async {
        let make = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
        let rig = Rig::new_on(make, id, true, false).await;
        let provider = ProviderKind::Claude;
        let name = rig.name();
        rig.shared.core.lock().await.sessions.remove(&rig.channel);
        seed_row(&rig, &name, Case::Admitted).await;
        let path = rig.root.path().join("parent.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"user","uuid":"a","message":{"content":"turn"}}"#,
                "\n",
                r#"{"type":"system","subtype":"turn_duration"}"#,
                "\n",
            ),
        )
        .unwrap();
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
        admit_hosted_execution(&name, "restarted");
        publish_restarted_source(id, &name, &path);
        assert_eq!(settled_reason(&rig.shared, &provider, id).await, "closed");
        withhold_hosted_execution(&name, Some("restarted"));
        let supervisor = LiveSupervisor::new(rig.shared.clone(), provider.clone(), id);
        let now = Instant::now();
        supervisor.tick_at(now).await;
        assert_eq!(supervisor.state()["reason"], "session_identity_unresolved");
        let stale = reading_now(&rig.shared, &provider, rig.channel).await;
        admit_hosted_execution(&name, "restarted");
        assert!(stale.publish_if_current(|| ()).await.is_none());
        supervisor
            .tick_at(now + LiveSupervisor::SUPERVISOR_TICK)
            .await;
        assert_ne!(supervisor.state()["reason"], "session_identity_unresolved");
        assert_eq!(settled_reason(&rig.shared, &provider, id).await, "closed");
    });
}

fn ended_markers(name: &str) {
    for (marker, value) in [
        ("host_kind", "tmux"),
        (
            crate::services::tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT,
            "claude_tui",
        ),
        ("spawn_nonce", "old"),
    ] {
        let path = marker_path(name, marker);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value).unwrap();
    }
}

async fn tick(rig: &Rig) -> crate::services::chat::watch::activity::Observed {
    let reading = reading_now(&rig.shared, &ProviderKind::Claude, rig.channel).await;
    reading.publish_if_current(|| ()).await;
    reading.observed
}

async fn seed_legacy(rig: &Rig, name: &str) -> String {
    let (provider, id) = (ProviderKind::Claude, rig.channel.get());
    let key = adk_session::build_namespaced_session_key(&rig.shared.token_hash, &provider, &name);
    let channel = id.to_string();
    upsert_hook_session_with_identity_pg(
        rig.shared.pg_pool.as_ref().unwrap(),
        HookSessionUpsert {
            session_key: &key,
            instance_id: Some("test-node"),
            agent_id: None,
            provider: provider.as_str(),
            status: "disconnected",
            session_info: None,
            model: None,
            tokens: None,
            cwd: None,
            thread_channel_id: None,
            channel_id: Some(&channel),
            claude_session_id: None,
            raw_provider_session_id: None,
            turn_start_nonce: None,
            dispatched_origin: false,
        },
        Some(CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &rig.shared.token_hash,
            channel_id: &channel,
        }),
    )
    .await
    .unwrap();
    key
}

async fn thread_rest(
    thread: u64,
    parent: u64,
) -> (
    Arc<AtomicUsize>,
    crate::services::chat::state::test_rest::Guard,
) {
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let counted = counted.clone();
        async move {
            if uri.path().ends_with(&format!("/channels/{thread}")) {
                counted.fetch_add(1, Ordering::SeqCst);
            }
            axum::Json(serde_json::json!({
                "id": thread.to_string(), "type": 11, "guild_id": "1",
                "parent_id": parent.to_string(), "name": "restarted-thread"
            }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = poise::serenity_prelude::HttpBuilder::new("test-token")
        .proxy(format!("http://{}", listener.local_addr().unwrap()))
        .ratelimiter_disabled(true)
        .build();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let guard = crate::services::chat::state::test_rest::install(Arc::new(http));
    (reads, guard)
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_channel_with_only_archived_session_evidence_drains_pg() {
    let provider = ProviderKind::Claude;
    let mut results = Vec::new();
    let rows = [
        (71_340_300, true, false),
        (71_340_301, false, false),
        (71_340_302, false, true),
    ];
    for (id, legacy, thread) in rows {
        let rig = Rig::new_on(
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage,
            id,
            legacy,
            false,
        )
        .await
        .with_owner_wake_probe();
        let name = rig.name();
        rig.shared.core.lock().await.sessions.remove(&rig.channel);
        rig.history(&name);
        let parent = if thread { id + 1_000 } else { id };
        let rest = if legacy {
            seed_legacy(&rig, &name).await;
            None
        } else {
            unname(&rig, parent);
            ended_markers(&name);
            Some(thread_rest(id, parent).await)
        };
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
        let boot = tick(&rig).await;
        let (reason, taken) = settle_and_take(&rig, (legacy, thread)).await;
        let notice = NoticeProbe::new(id);
        let now = tokio::time::Instant::now();
        let grace = std::time::Duration::from_secs(61);
        notice
            .tick(
                reading_now(&rig.shared, &provider, rig.channel).await,
                now - grace,
            )
            .await;
        notice
            .tick(reading_now(&rig.shared, &provider, rig.channel).await, now)
            .await;
        let fetched = rest.is_some_and(|(reads, _)| reads.load(Ordering::SeqCst) > 0);
        results.push((
            (legacy, thread, fetched),
            (boot.activity, boot.reason),
            (reason, taken, notice.notice_count()),
        ));
    }
    let drained = (Activity::Idle, "no_session");
    let settled = ("no_session", true, 0);
    assert_eq!(
        results,
        [
            ((true, false, false), drained, settled),
            ((false, false, false), drained, settled),
            ((false, true, true), drained, settled),
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_hosted_legacy_row_holds_only_while_it_may_run_pg() {
    let make = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    let rig = Rig::new_on(make, 71_340_421, true, false).await;
    let name = rig.name();
    rig.shared.core.lock().await.sessions.remove(&rig.channel);
    rig.history(&name);
    let key = seed_legacy(&rig, &name).await;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(rig.channel.get());
    for (status, expected) in [
        ("idle", Activity::Idle),
        ("aborted", Activity::Idle),
        ("turn_active", Activity::Unknown),
    ] {
        sqlx::query("UPDATE sessions SET status = $2 WHERE session_key = $1")
            .bind(&key)
            .bind(status)
            .execute(rig.pool())
            .await
            .unwrap();
        assert_eq!(tick(&rig).await.activity, expected, "{status}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_nameless_channel_without_a_session_row_reads_no_session_pg() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    let make = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    for (id, thread) in [(71_340_430, false), (71_340_431, true)] {
        let rig = Rig::new_on(make, id, true, false)
            .await
            .with_owner_wake_probe();
        rig.shared.core.lock().await.sessions.remove(&rig.channel);
        let parent = if thread { id + 1_000 } else { id };
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("test-node"),
            &[(parent, "test-node")],
        )
        .with_screen();
        let _relation = thread.then(|| force_relation_for_test(id, Relation::Child { parent }));
        unname(&rig, parent);
        let _rest = thread_rest(id, parent).await;
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
        assert_eq!(
            settle_and_take(&rig, thread).await,
            ("no_session", true),
            "thread={thread}"
        );
        seed_row(&rig, &rig.name(), Case::Pending).await;
        assert_eq!(
            tick(&rig).await.reason,
            "session_identity_unresolved",
            "thread={thread}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_channel_with_only_an_old_hosted_candidate_trace_reads_no_session_pg() {
    let make = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    for (id, named, host) in [
        (71_340_440, true, "herdr_core"),
        (71_340_441, false, "herdr_core"),
        (71_340_442, true, "rex"),
        (71_340_443, false, "rex"),
    ] {
        let rig = Rig::new_on(make, id, true, false)
            .await
            .with_owner_wake_probe();
        if !named {
            rig.shared.core.lock().await.sessions.remove(&rig.channel);
            unname(&rig, id);
        }
        let old = ProviderKind::Claude.build_tmux_session_name(&format!("before-rename-{id}"));
        rig.history(&old);
        let marker = marker_path(&old, "host_kind");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, host).unwrap();
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
        assert_eq!(
            settle_and_take(&rig, named).await,
            ("no_session", true),
            "named={named} host={host}"
        );
        std::fs::write(&marker, "process").unwrap();
        assert_eq!(
            tick(&rig).await.reason,
            "session_identity_unresolved",
            "named={named} host={host}"
        );
        std::fs::write(&marker, host).unwrap();
        seed_row(&rig, &old, Case::Pending).await;
        assert_eq!(
            tick(&rig).await.reason,
            "session_identity_unresolved",
            "named={named} host={host}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_thread_whose_parent_read_fails_keeps_hold_pg() {
    let id = 71_340_410;
    let make = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    let rig = Rig::new_on(make, id, false, false).await;
    let name = rig.name();
    rig.shared.core.lock().await.sessions.remove(&rig.channel);
    rig.history(&name);
    unname(&rig, id + 1_000);
    ended_markers(&name);
    let (log, _rest) = crate::services::chat::state::test_rest::recording_mock(1, id).await;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let boot = reading_now(&rig.shared, &ProviderKind::Claude, rig.channel)
        .await
        .observed;
    let log = log.lock().unwrap();
    let reads = log.iter().filter(|r| *r == &("GET".into(), id)).count();
    assert_ne!(boot.activity, Activity::Idle, "{}", boot.reason);
    assert!(reads > 0, "the thread parent was never read");
}

struct RoutineThread {
    rig: Rig,
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    _relation: crate::services::session_host::surface_policy::ForcedRelation,
    _rest: crate::services::chat::state::test_rest::Guard,
}

async fn routine_thread(id: u64, run: Option<&str>) -> RoutineThread {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    let make = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    let rig = Rig::new_on(make, id, false, false)
        .await
        .with_owner_wake_probe();
    rig.shared.core.lock().await.sessions.remove(&rig.channel);
    let parent = id + 1_000;
    let hosts =
        crate::config::session_hosts::force_for_test(Some("test-node"), &[(parent, "test-node")])
            .with_screen();
    let relation = force_relation_for_test(id, Relation::Child { parent });
    unname(&rig, parent);
    let routine = ProviderKind::Claude.build_tmux_session_name(&format!("routine-probe-{id}"));
    rig.history(&routine);
    ended_markers(&routine);
    let canonical = ProviderKind::Claude.build_tmux_session_name(&format!("s1e-cc-t{id}"));
    let key = seed_legacy(&rig, &canonical).await;
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    sqlx::query(
        "UPDATE sessions SET status = 'idle', thread_channel_id = channel_id WHERE session_key = $1",
    )
    .bind(&key)
    .execute(pool)
    .await
    .unwrap();
    if let Some(status) = run {
        sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('r', 'r.js', 'r')")
            .execute(pool)
            .await
            .unwrap();
        let thread = id.to_string();
        let result = (status != "running").then(|| {
            serde_json::json!({
                "channel_id": thread, "discord_thread_id": thread,
                "parent_channel_id": parent.to_string(), "execution_mode": "process",
            })
        });
        sqlx::query("INSERT INTO routine_runs (id, routine_id, status, action, turn_id, result_json, run_spec) VALUES ('run', 'r', $1, 'agent', $2, $3, $4)")
            .bind(status)
            .bind(format!("discord:{id}:1"))
            .bind(result)
            .bind(serde_json::json!({"discord_thread_id": thread, "execution_mode": "process"}))
            .execute(pool)
            .await
            .unwrap();
    }
    let (_, rest) = thread_rest(id, parent).await;
    RoutineThread {
        rig,
        _hosts: hosts,
        _relation: relation,
        _rest: rest,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_routine_thread_with_tmux_history_and_an_idle_row_drains_pg() {
    let provider = ProviderKind::Claude;
    let mut results = Vec::new();
    for (id, run) in [(71_340_500, Some("succeeded")), (71_340_501, None)] {
        let thread = routine_thread(id, run).await;
        let rig = &thread.rig;
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
        let boot = tick(rig).await;
        let (reason, taken) = settle_and_take(rig, run).await;
        let notice = NoticeProbe::new(id);
        let now = tokio::time::Instant::now();
        let grace = std::time::Duration::from_secs(61);
        notice
            .tick(
                reading_now(&rig.shared, &provider, rig.channel).await,
                now - grace,
            )
            .await;
        notice
            .tick(reading_now(&rig.shared, &provider, rig.channel).await, now)
            .await;
        results.push((
            run,
            (boot.activity, boot.reason),
            (reason, taken, notice.notice_count()),
        ));
    }
    let drained = (Activity::Idle, "no_session");
    let settled = ("no_session", true, 0);
    assert_eq!(
        results,
        [
            (Some("succeeded"), drained, settled),
            (None, drained, settled)
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_routine_thread_holds_while_a_run_or_its_canonical_row_may_run_pg() {
    let id = 71_340_510;
    let thread = routine_thread(id, Some("running")).await;
    let rig = &thread.rig;
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let claimed = tick(rig).await;
    sqlx::query(
        "UPDATE routine_runs SET status = 'succeeded', finished_at = NOW(),
                result_json = jsonb_build_object('discord_thread_id', $1::text) WHERE id = 'run'",
    )
    .bind(id.to_string())
    .execute(pool)
    .await
    .unwrap();
    let finished = tick(rig).await;
    sqlx::query("UPDATE sessions SET status = 'turn_active' WHERE channel_id = $1")
        .bind(id.to_string())
        .execute(pool)
        .await
        .unwrap();
    let active = tick(rig).await;
    let unresolved = (Activity::Unknown, "session_identity_unresolved");
    assert_eq!(
        [
            (claimed.activity, claimed.reason),
            (finished.activity, finished.reason),
            (active.activity, active.reason),
        ],
        [unresolved, (Activity::Idle, "no_session"), unresolved]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_routine_thread_with_unread_routine_owner_stays_unknown_pg() {
    let id = 71_340_521;
    let thread = routine_thread(id, Some("succeeded")).await;
    let rig = &thread.rig;
    sqlx::query("ALTER TABLE routine_runs RENAME COLUMN run_spec TO hidden_run_spec")
        .execute(rig.shared.pg_pool.as_ref().unwrap())
        .await
        .unwrap();
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let boot = tick(rig).await;
    assert_eq!(
        (boot.activity, boot.reason),
        (Activity::Unknown, "session_probe_failed")
    );
}

#[path = "hosted_chain_tests.rs"]
mod chain;

#[path = "owner_verdict_tests.rs"]
mod owner_verdict;

#[path = "hosted_unsent_retire_tests.rs"]
mod unsent_retire;

fn presence_runtime(id: u64) -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .on_thread_start(move || {
            std::mem::forget(
                crate::config::session_hosts::force_for_test(
                    Some("test-node"),
                    &[(id, "test-node")],
                )
                .with_screen(),
            );
            let root = crate::config::runtime_root();
            crate::services::tui_prompt_dedupe::binding_events::set_test_root(root.as_deref());
        })
        .build()
        .unwrap()
}

#[test]
fn hosted_bound_supervisor_and_rehydrate_skip_idle_pg_and_wake_on_session_change_pg() {
    use crate::logging::pg_census::test_access::acquire_census;
    use crate::services::chat::{
        pg_wakeup::{FALLBACK, Topic, subscribe},
        recovery::session_reader::reconnect_restarted_sessions_with_shared,
        watch::{activity::activity_now, supervisor::tests::LiveSupervisor},
    };
    use tokio::time::{Duration, Instant, timeout};

    let id = 71_340_597;
    presence_runtime(id).block_on(async {
        let make = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
        let rig = Rig::new_on(make, id, true, false).await;
        let provider = ProviderKind::Claude;
        let name = rig.name();
        let pool = rig.shared.pg_pool.as_ref().unwrap();
        seed_row(&rig, &name, Case::Admitted).await;
        let total = Arc::new(AtomicUsize::new(0));
        let counter = total.clone();
        let measured = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_time_level(log::LevelFilter::Debug)
            .before_acquire(move |_, _| {
                counter.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(true) })
            })
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap();
        let mut wake = subscribe(&measured, Topic::PresenceUnbound);
        let limit = Duration::from_secs(5);
        timeout(limit, wake.changed()).await.unwrap();
        let shared = make(Some(measured));
        let path = rig.root.path().join("parent.jsonl");
        std::fs::write(&path, concat!(
            r#"{"type":"user","uuid":"a","message":{"content":"turn"}}"#,
            "\n",
            r#"{"type":"system","subtype":"turn_duration","timestamp":"2026-09-21T23:13:20+09:00"}"#,
            "\n \n",
        )).unwrap();
        let ended = std::time::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(ended + Duration::from_secs(3600)).unwrap();
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
        admit_hosted_execution(&name, "restarted");
        publish_restarted_source(id, &name, &path);
        let (dispatch, counts) = acquire_census();
        let _capture = tracing::dispatcher::set_default(&dispatch);
        let pass = || {
            let shared = shared.clone();
            let dispatch = dispatch.clone();
            tokio::task::spawn_blocking(move || {
                let _capture = tracing::dispatcher::set_default(&dispatch);
                reconnect_restarted_sessions_with_shared(&shared, &ProviderKind::Claude);
            })
        };
        assert_eq!(settled_reason(&shared,&provider,id).await,"closed");
        pass().await.unwrap();
        let worker = LiveSupervisor::new(shared.clone(), provider.clone(), id);
        let at = Instant::now();
        let tick = LiveSupervisor::SUPERVISOR_TICK;
        worker.tick_at(at).await;
        assert_eq!(worker.state()["reason"], "closed");
        let signal = || crate::services::chat::watch::supervisor::snapshot()[id.to_string()].clone();
        assert_eq!(signal(), serde_json::json!(["done", 1_790_000_000]));
        let labels = ["turn_presence.supervisor", "turn_presence.rehydrate"];
        let warm = labels.map(&counts);
        assert!(warm.iter().all(|n| *n > 0), "{warm:?}");
        let before = total.load(Ordering::SeqCst);
        for i in 1..=5 {
            worker.tick_at(at + tick * i).await;
            assert_eq!(worker.state()["reason"], "closed");
            if i % 2 == 0 {
                pass().await.unwrap();
            }
        }
        let delta_acquires = total.load(Ordering::SeqCst) - before;
        assert_eq!(delta_acquires, 0, "{warm:?} -> {:?}", labels.map(&counts));
        assert_eq!(labels.map(&counts), warm);
        let reads = counts("turn_presence.read");
        assert_eq!(activity_now(&shared, &provider, rig.channel).await.reason, "closed");
        assert!(counts("turn_presence.read") > reads);
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, r#"{{"type":"user","uuid":"b","message":{{"content":"next"}}}}"#).unwrap();
        writeln!(file, r#"{{"type":"system","subtype":"turn_duration","timestamp":"2026-09-21T23:13:22+09:00"}}"#).unwrap();
        assert_eq!(settled_reason(&shared,&provider,id).await,"closed");
        worker.tick_at(at + tick * 6).await;
        assert_eq!(signal(), serde_json::json!(["done", 1_790_000_002]));
        writeln!(file, r#"{{"type":"user","uuid":"c","message":{{"content":"again"}}}}"#).unwrap();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("ALTER TABLE sessions DISABLE TRIGGER adk_presence_sessions_wakeup").execute(&mut *tx).await.unwrap();
        let replaced = sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE channel_id = $1")
            .bind(id.to_string()).bind(serde_json::to_value(hosted_record(&rig,&name,Case::Admitted,"replacement")).unwrap()).execute(&mut *tx).await.unwrap();
        assert_eq!(replaced.rows_affected(), 1);
        sqlx::query("ALTER TABLE sessions ENABLE TRIGGER adk_presence_sessions_wakeup").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        crate::services::tui_prompt_dedupe::install_hosted_execution(&name, "replacement");
        admit_hosted_execution(&name, "replacement");
        log_turn_source(&provider, id, &name, "replacement", &path);
        crate::services::tui_prompt_dedupe::binding_events::forget_channel_for_tests(id);
        assert_eq!(settled_reason(&shared,&provider,id).await,"open");
        worker.tick_at(at + tick * 6 + tick / 2).await;
        assert_eq!(worker.state()["reason"], "open");
        assert_eq!(signal()[0], "working");
        for (i, state, expected) in [(7, "retired", false), (8, "bound", true), (9, "retired", true)] {
            let mut tx = pool.begin().await.unwrap();
            if i == 9 {
                sqlx::query("ALTER TABLE sessions DISABLE TRIGGER adk_presence_sessions_wakeup").execute(&mut *tx).await.unwrap();
            }
            let change = sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(hosted_execution, '{state}', to_jsonb($1::text)) WHERE channel_id = $2")
                .bind(state).bind(id.to_string()).execute(&mut *tx).await.unwrap();
            assert_eq!(change.rows_affected(), 1);
            if i == 9 {
                sqlx::query("ALTER TABLE sessions ENABLE TRIGGER adk_presence_sessions_wakeup").execute(&mut *tx).await.unwrap();
            }
            tx.commit().await.unwrap();
            if i != 9 {
                timeout(limit, wake.changed()).await.unwrap();
            }
            timeout(limit, async {
                worker.tick_at(at + tick * i).await;
                while worker.state()["reason"] == "catching_up" {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    worker.tick_at(at + tick * i).await;
                }
            }).await.unwrap();
            let state = worker.state();
            assert_eq!(state["reason"] == "open", expected, "tick {i}: {state}");
        }
        worker.tick_at(at + tick * 8 + FALLBACK).await;
        assert_ne!(worker.state()["reason"], "open");
        pass().await.unwrap();
        assert!(counts(labels[1]) > warm[1]);
    });
}

async fn open_osc_thread(
    rig: &Rig,
    core: &FakeCore,
    parent: u64,
) -> (std::path::PathBuf, OscThread) {
    let (id, name, provider) = (rig.channel.get(), rig.name(), ProviderKind::Claude);
    let path = rig.root.path().join("thread.jsonl");
    std::fs::write(
        &path,
        b"{\"type\":\"user\",\"uuid\":\"a\",\"message\":{\"content\":\"turn\"}}\n",
    )
    .unwrap();
    let turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let mut child = hosted_record(rig, &name, Case::Open, "restarted");
    let mut owner = child.owner.clone();
    owner.logical_key = "parent".into();
    owner.channel_id = parent.to_string();
    let mut other = record(&owner, "parent", HostedState::Bound);
    drop(core.take_over(&mut other, &[]));
    core.world().sessions[0].report("idle");
    seed_row(rig, &name, Case::Open).await;
    drop(core.take_over_stored(rig.pool(), &mut child, &[]).await);
    let config = boot_config(
        ("test-node", &parent.to_string(), &provider),
        core.kind(),
        &[core],
    );
    let hosts = crate::config::session_hosts::force_config_for_test(&config).with_screen();
    let relation = force_relation_for_test(id, Relation::Child { parent });
    admit_hosted_execution(&name, "restarted");
    publish_restarted_source(id, &name, &path);
    assert_eq!(settled_reason(&rig.shared, &provider, id).await, "open");
    (path, (turn, hosts, relation))
}

#[test]
fn a_live_thread_warns_when_its_binding_stays_on_the_old_session_pg() {
    use crate::services::chat::watch::activity::Reading;
    use crate::services::tui_prompt_dedupe as bindings;
    let id = 71_341_836;
    let core = FakeCore::start(crate::services::session_host::HostKind::HerdrCore);
    presence_runtime(id).block_on(async {
        let rig = Rig::new(id, true, false).await;
        let (path, _held) = open_osc_thread(&rig, &core, id + 1).await;
        let registry = crate::services::chat::outbound::registry::new_registry();
        registry.register("claude".into(), rig.shared.clone()).await;
        core.world().sessions[1].report("working");
        Reading::supervised_for_tests(&rig.shared, rig.channel).await;
        std::fs::File::open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        bindings::record_hook_adopted_claude_session_id(&rig.name(), "next");
        let snapshot = registry.snapshot_watcher_state(id).await.unwrap();
        assert_eq!(
            snapshot.transcript_binding_stall,
            "frozen_after_session_rotation"
        );
        core.world().sessions[1].end(Some(0));
        Reading::supervised_for_tests(&rig.shared, rig.channel).await;
        assert_eq!(
            registry
                .snapshot_watcher_state(id)
                .await
                .unwrap()
                .transcript_binding_stall,
            "none"
        );
        bindings::forget_hook_adopted_claude_session_id(&rig.name());
        drop(registry);
        rig.close().await;
    });
}

#[test]
fn osc7501_thread_rejects_late_completion_after_a_new_turn_or_execution_pg() {
    use crate::services::chat::watch::activity::Reading;
    use crate::services::session_host::HostKind;
    let (id, parent) = (71_341_810, 71_341_811);
    let provider = ProviderKind::Claude;
    let core = FakeCore::start(HostKind::HerdrCore);
    presence_runtime(id).block_on(async {
        let rig = Rig::new(id, true, false).await;
        let name = rig.name();
        let mut replacement = hosted_record(&rig, &name, Case::Open, "replacement");
        let (path, _held) = open_osc_thread(&rig, &core, parent).await;
        let read = || Reading::supervised_for_tests(&rig.shared, rig.channel);
        core.world().sessions[1].report("working");
        core.world().sessions[1].report("done");
        let ended = read().await;
        assert_eq!(ended.observed.reason, "osc_done");
        assert!(ended.closed_boundary().is_err());
        core.world().sessions[1].report("working");
        let working = read().await;
        assert_eq!(working.observed.reason, "osc_working");
        assert!(working.publish_if_current(|| ()).await.is_some());
        assert!(ended.publish_if_current(|| ()).await.is_none());
        core.world().sessions[1].report("done");
        let late = read().await;
        assert_eq!(late.observed.reason, "osc_done");
        core.world().sessions[1].end(Some(0));
        drop(
            core.take_over_stored(rig.pool(), &mut replacement, &[])
                .await,
        );
        crate::services::tui_prompt_dedupe::install_hosted_execution(&name, "replacement");
        admit_hosted_execution(&name, "replacement");
        log_turn_source(&provider, id, &name, "replacement", &path);
        crate::services::tui_prompt_dedupe::binding_events::forget_channel_for_tests(id);
        core.world().sessions[2].report("working");
        assert!(late.publish_if_current(|| ()).await.is_none());
        let current = read().await;
        assert_eq!(current.observed.reason, "osc_working");
        assert!(current.publish_if_current(|| ()).await.is_some());
        rig.close().await;
    });
}

#[test]
fn osc7501_thread_background_shell_stops_typing_until_the_notification_turn_pg() {
    use crate::services::session_host::HostKind;
    for (id, kind) in [
        (71_341_832, HostKind::Rex),
        (71_341_830, HostKind::HerdrCore),
    ] {
        background_shell(id, FakeCore::start(kind));
    }
}

fn background_shell(id: u64, core: FakeCore) {
    use crate::services::chat::watch::{
        activity::{
            Reading,
            tests::{compact_fixture, end, prompt, write},
        },
        supervisor::{Action, Presence, apply},
    };
    use serde_json::json;
    use tokio::time::{Duration, Instant};

    presence_runtime(id).block_on(async {
        let rig = Rig::new(id, true, false).await;
        let (path, _held) = open_osc_thread(&rig, &core, id + 1).await;
        let mut presence = Presence::default();
        let start = Instant::now();
        let probe = NoticeProbe::new(id);
        let mut tick = async |ms, expected, head, typing| {
            let at = start + Duration::from_millis(ms);
            let read = Reading::supervised_for_tests(&rig.shared, rig.channel).await;
            assert_eq!(
                read.observed.activity, expected,
                "{:?} {ms}ms: {:?} {:?}",
                core.kind(), read.observed, read.closed_boundary()
            );
            let actions = read
                .publish_if_current(|| {
                    apply(&mut presence, id, at, &read, (false, head, true), None)
                })
                .await
                .unwrap();
            assert_eq!(probe.broadcasts(read).await, typing, "{:?} {ms}ms", core.kind());
            actions
        };
        let report = |state| core.world().sessions[1].report(state);
        report("working");
        tick(0, Activity::Busy, None, true).await;
        report("done");
        tick(1_300, Activity::Idle, None, false).await;
        assert_eq!(core.world().sessions[1].turn, 1);

        report("working");
        tick(2_000, Activity::Busy, None, false).await;
        write(&path, &[end()]);
        tick(2_100, Activity::Busy, None, false).await;
        let shell = json!({"type":"user","uuid":"b","message":{"content":"sleep 45"}});
        write(&path, &[shell, end()]);
        report("working");
        assert_eq!(core.world().sessions[1].turn, 1);
        assert_eq!(
            tick(5_000, Activity::Idle, Some(7), false).await,
            [Action::WakeOwner]
        );
        tick(44_000, Activity::Idle, None, false).await;
        let note = "<task-notification>done</task-notification>";
        let notice = |id: &str| json!({
            "type":"user", "uuid":id, "turnOrigin":"task_notification",
            "origin":{"kind":"task-notification"}, "promptSource":"system",
            "message":{"content":note}
        });
        write(&path, &[notice("c")]);
        assert!(matches!(
            tick(47_000, Activity::Busy, None, true).await.as_slice(),
            [Action::Typing(_)]
        ));
        let stop = |context: &[&str]| {
            json!({"type":"system","subtype":"stop_hook_summary","toolUseID":"stop",
                "preventedContinuation":false,"hookErrors":[],"hookAdditionalContext":context})
        };
        write(&path, &[stop(&["continue"])]);
        tick(47_100, Activity::Busy, None, true).await;
        write(&path, &[stop(&[])]);
        tick(47_200, Activity::Idle, None, false).await;
        write(&path, &[end()]);
        report("done");
        tick(48_000, Activity::Idle, None, false).await;
        assert_eq!(core.world().sessions[1].turn, 2);

        let enqueue = |body: &str| json!({"type":"queue-operation","operation":"enqueue","content":body});
        let dequeue = json!({"type":"queue-operation","operation":"dequeue"});
        write(&path, &[enqueue(note), dequeue.clone(), notice("d")]);
        report("working");
        tick(49_000, Activity::Busy, None, true).await;
        let event = r#"<event nonce="n" kind="repl-eval" eval="7" status="settled"><result>ok</result></event>"#;
        let poll = |body: &str| json!({"type":"attachment","attachment":{"type":"poll_events","envelopes":[body]}});
        write(&path, &[
            json!({"type":"assistant","uuid":"p","apiBlockIndex":0,"message":{"id":"p","stop_reason":"tool_use",
                "content":[{"type":"tool_use","id":"poll","name":"Poll","input":{}}]}}),
            enqueue(event), dequeue.clone(),
            json!({"type":"attachment","attachment":{"type":"hook_success","hookEvent":"PreToolUse"}}),
            poll(event),
            json!({"type":"user","parentUuid":"p","message":{"content":[{"type":"tool_result","tool_use_id":"poll","content":event}]}}),
        ]);
        let wake = r#"<event kind="repl-eval" eval="9" status="settled"></event>"#;
        let poll_wakes = |left: u64| json!({"type":"attachment","attachment":{"type":"poll_events",
            "pollCall":"poll2","envelopes":[],"kinds":[],"remainingWakeCount":left}});
        write(&path, &[
            json!({"type":"assistant","uuid":"p2","apiBlockIndex":0,"message":{"id":"p2","stop_reason":"tool_use",
                "content":[{"type":"tool_use","id":"poll2","name":"Poll","input":{}}]}}),
            enqueue(wake), dequeue.clone(),
            json!({"type":"attachment","attachment":{"type":"hook_success","hookEvent":"PreToolUse"}}),
            poll_wakes(0),
            json!({"type":"user","parentUuid":"p2","message":{"content":[{"type":"tool_result","tool_use_id":"poll2","content":"done"}]}}),
        ]);
        tick(119_000, Activity::Busy, None, true).await;
        write(&path, &[
            json!({"type":"assistant","uuid":"r","apiBlockIndex":0,"message":{"id":"r","stop_reason":"end_turn",
                "content":[{"type":"text","text":"done"}]}}),
            stop(&[]), end(),
        ]);
        tick(129_000, Activity::Idle, None, false).await;
        let human = prompt("f");
        let more = enqueue(human["message"]["content"].as_str().unwrap());
        let next = event.replace("eval=\"7\"", "eval=\"8\"");
        write(&path, &[notice("e"), more.clone(), enqueue(&next), dequeue.clone(), poll(&next)]);
        tick(129_100, Activity::Busy, None, true).await;
        write(&path, &[human]);
        tick(135_100, Activity::Busy, None, true).await;
        write(&path, &[end()]);
        tick(135_200, Activity::Idle, None, false).await;
        write(&path, &[notice("g"), more, dequeue.clone(), poll(event), poll_wakes(0), end()]);
        tick(138_200, Activity::Busy, None, false).await;
        write(&path, &[prompt("h"), end()]);
        tick(141_200, Activity::Idle, None, false).await;
        let another = wake.replace("eval=\"9\"", "eval=\"10\"");
        write(&path, &[prompt("k"), enqueue(wake), enqueue(&another), dequeue.clone(),
            dequeue.clone(), enqueue(note), poll_wakes(0)]);
        tick(141_300, Activity::Busy, None, true).await;
        write(&path, &[json!({"type":"queue-operation","operation":"remove",
            "reason":"absorbed_mid_turn","content":note}),
            json!({"type":"attachment","attachment":{"type":"queued_command",
                "commandMode":"task-notification","prompt":note}}), end()]);
        tick(141_400, Activity::Idle, None, false).await;
        write(&path, &[enqueue(wake), dequeue.clone()]);
        let showing = async || probe.broadcasts(Reading::supervised_for_tests(&rig.shared, rig.channel).await).await;
        assert!(!showing().await);
        write(&path, &[notice("o"), enqueue(&another), dequeue.clone(), end()]);
        assert!(!showing().await);
        let absorbed = json!({"type":"queue-operation","operation":"remove",
            "reason":"absorbed_mid_turn","content":wake});
        write(&path, &[enqueue(wake), absorbed]);
        tick(141_430, Activity::Busy, None, false).await;
        write(&path, &[notice("q"), end()]);
        tick(141_440, Activity::Idle, None, false).await;
        write(&path, &[enqueue(note), dequeue.clone(), notice("l"), enqueue(wake), dequeue.clone(),
            poll_wakes(1), end()]);
        tick(141_500, Activity::Busy, None, false).await;
        write(&path, &[notice("m"), enqueue(note), poll_wakes(0), end()]);
        tick(141_600, Activity::Busy, None, false).await;
        write(&path, &[dequeue, notice("n"), end()]);
        tick(141_700, Activity::Idle, None, false).await;
        write(&path, &compact_fixture()[3..]);
        write(&path, &[notice("i")]);
        tick(144_200, Activity::Busy, None, true).await;
        write(&path, &[json!({"type":"user","message":{"content":"[Request interrupted by user]"}})]);
        tick(147_200, Activity::Idle, None, false).await;
        write(&path, &[notice("j")]);
        tick(150_200, Activity::Busy, None, true).await;
        write(&path, &[json!({"type":"assistant","isApiErrorMessage":true,"error":"rate_limit",
            "uuid":"error","message":{"id":"error","content":[{"type":"text","text":"API Error"}]}})]);
        report("error");
        tick(153_200, Activity::Idle, None, false).await;
        use crate::services::chat::watch::activity::{WATCHES, lock};
        report("working");
        write(&path, &[prompt("early"), end()]);
        assert!(!showing().await);
        report("done");
        let _ = crate::services::chat::watch::activity::external_turn_hold(
            &rig.shared, &ProviderKind::Claude, rig.channel,
        ).await;
        let mut next = prompt("immediate");
        next["timestamp"] = json!(chrono::DateTime::from_timestamp_millis(core.world().sessions[1].status_ms + 1));
        write(&path, &[next]);
        assert!(showing().await);
        assert!(showing().await);
        report("working");
        assert!(showing().await);
        report("done");
        assert!(!showing().await);
        lock(&WATCHES).remove(&id);
        assert!(!showing().await);
        settled_reason(&rig.shared, &ProviderKind::Claude, id).await;
        assert!(!showing().await);
        report("working");
        assert!(!showing().await);
        let fixture = |name: &str| {
            std::fs::read_to_string(std::path::Path::new(crate::runtime_layout::REPO_ROOT)
                .join("tests/fixtures/claude_compact").join(name)).unwrap()
                .lines().map(|row| serde_json::from_str::<serde_json::Value>(row).unwrap()).collect::<Vec<_>>()
        };
        let compact = fixture("local-command-2.1.322.jsonl");
        write(&path, &compact[2..3]);
        assert!(!showing().await);
        for command in ["/cost", "/context"] {
            let mut local = prompt(command);
            local["message"]["content"] = json!(format!("<command-name>{command}</command-name>"));
            write(&path, &[local]);
            assert!(!showing().await);
        }
        write(&path, &compact[3..4]);
        assert!(showing().await);
        write(&path, &compact[4..5]);
        assert!(!showing().await);
        let rejected = fixture("rejected-2.1.358.jsonl");
        write(&path, &rejected[..2]);
        assert!(showing().await);
        write(&path, &rejected[2..]);
        assert!(!showing().await);
        rig.close().await;
    });
}

#[test]
fn osc7501_permission_does_not_keep_a_finished_background_turn_busy_pg() {
    use crate::services::chat::watch::activity::{
        Reading,
        tests::{end, write},
    };
    let id = 71_341_840;
    let core = FakeCore::start(crate::services::session_host::HostKind::HerdrCore);
    presence_runtime(id).block_on(async {
        let rig = Rig::new(id, true, false).await;
        let (path, _held) = open_osc_thread(&rig, &core, id + 1).await;
        let read = || Reading::supervised_for_tests(&rig.shared, rig.channel);
        core.world().sessions[1].report("working");
        assert_eq!(read().await.observed.activity, Activity::Busy);
        let shell = serde_json::json!({
            "type":"assistant", "uuid":"b", "apiBlockIndex":0,
            "message":{"id":"b", "role":"assistant", "stop_reason":"tool_use",
                "content":[{"type":"tool_use", "id":"shell", "name":"Bash",
                    "input":{"command":"sleep 45", "run_in_background":true}}]}
        });
        write(&path, &[shell]);
        core.world().sessions[1].ask("permission", "Allow Bash?");
        assert_eq!(read().await.observed.reason, "osc_permission");
        core.world().sessions[1].report("working");
        assert_eq!(read().await.observed.reason, "osc_working");
        write(&path, &[end()]);
        assert_eq!(read().await.observed.activity, Activity::Idle);
        core.world().sessions[1].ask("permission", "Allow background work?");
        assert_eq!(read().await.observed.reason, "osc_permission");
        core.world().sessions[1].report("working");
        assert_eq!(read().await.observed.activity, Activity::Idle);
        core.world().sessions[1].report("done");
        core.world().sessions[1].report("working");
        core.world().sessions[1].ask("permission", "Allow new work?");
        assert_eq!(read().await.observed.reason, "osc_permission");
        core.world().sessions[1].report("working");
        assert_eq!(read().await.observed.activity, Activity::Busy);
        rig.close().await;
    });
}

#[test]
fn osc7501_finished_background_turn_stays_idle_after_a_restart_pg() {
    use crate::services::chat::watch::activity::{
        Reading, WATCHES, lock,
        tests::{end, write},
    };
    let id = 71_341_850;
    let core = FakeCore::start(crate::services::session_host::HostKind::HerdrCore);
    presence_runtime(id).block_on(async {
        let rig = Rig::new(id, true, false).await;
        let (path, _held) = open_osc_thread(&rig, &core, id + 1).await;
        let read = || Reading::supervised_for_tests(&rig.shared, rig.channel);
        core.world().sessions[1].report("working");
        assert_eq!(read().await.observed.activity, Activity::Busy);
        write(&path, &[end()]);
        assert_eq!(read().await.observed.activity, Activity::Idle);
        lock(&WATCHES).remove(&id);
        let probe = NoticeProbe::new(id);
        let mut restarted = read().await.observed;
        for _ in 0..100 {
            assert_ne!(restarted.activity, Activity::Busy, "{restarted:?}");
            if restarted.activity == Activity::Idle {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            restarted = read().await.observed;
        }
        assert_eq!(restarted.activity, Activity::Idle, "{restarted:?}");
        assert!(!probe.broadcasts(read().await).await);
        let wake = r#"<event kind="repl-eval" eval="9" status="settled"></event>"#;
        write(&path, &[
            serde_json::json!({"type":"queue-operation","operation":"enqueue","content":wake}),
            serde_json::json!({"type":"queue-operation","operation":"dequeue"}),
        ]);
        lock(&WATCHES).remove(&id);
        settled_reason(&rig.shared, &ProviderKind::Claude, id).await;
        assert!(!probe.broadcasts(read().await).await);
        let next = serde_json::json!({"type":"user", "uuid":"b", "message":{"content":"next"}});
        write(&path, &[next]);
        assert_eq!(read().await.observed.activity, Activity::Busy);
        let notice = serde_json::json!({"type":"user","uuid":"c","origin":{"kind":"task-notification"},
            "message":{"content":"<task-notification>done</task-notification>"}});
        write(&path, &[end(), notice]);
        lock(&WATCHES).remove(&id);
        assert_eq!(settled_reason(&rig.shared, &ProviderKind::Claude, id).await, "open");
        assert!(probe.broadcasts(read().await).await);
        write(&path, &[end()]);
        assert_eq!(read().await.observed.activity, Activity::Idle);
        assert!(!probe.broadcasts(read().await).await);
        rig.close().await;
    });
}

#[test]
fn reattached_source_keeps_the_osc_question_and_wakes_the_queue_once_pg() {
    use crate::services::chat::status::runtime_registry;
    use crate::services::chat::terminal::rehydration::OBSERVER_BUSY_FOR_TESTS;
    use crate::services::chat::watch::supervisor::{snapshot, tests::LiveSupervisor};
    use crate::services::tui_prompt_dedupe as dedupe;
    static WAKES: AtomicUsize = AtomicUsize::new(0);
    let id = 71_341_820;
    let provider = ProviderKind::Claude;
    let core = FakeCore::start(crate::services::session_host::HostKind::HerdrCore);
    presence_runtime(id).block_on(async {
        let mut rig = Rig::new(id, true, false).await;
        Arc::get_mut(&mut rig.shared).unwrap().owner_wake = |_, _| {
            WAKES.fetch_add(1, Ordering::SeqCst);
        };
        let (name, shared) = (rig.name(), rig.shared.clone());
        let _held = open_osc_thread(&rig, &core, id + 1).await;
        let binding = dedupe::runtime_binding_for_tmux_session(&name).unwrap();
        let attach = || {
            dedupe::clear_tmux_runtime_binding(&name);
            dedupe::register_rehydrated_tmux_runtime_binding("claude", &name, id, binding.clone())
        };
        assert!(attach());
        assert_eq!(settled_reason(&shared, &provider, id).await, "open");
        let context =
            crate::services::chat::queue_persistence_context(&shared, &provider, rig.channel);
        admit_v2_fixture(
            &shared.mailbox(rig.channel),
            rig.channel,
            queued(9),
            &context,
        )
        .await
        .unwrap();
        core.world().sessions[1].ask("question", "which one?");
        let supervisor = LiveSupervisor::new(shared.clone(), provider.clone(), id);
        supervisor.tick().await;
        let asked = snapshot()[id.to_string()].clone();
        assert_eq!(asked[0], "blocked");
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        registry.register("claude".into(), shared).await;
        runtime_registry::publish_runtime_registry(&registry);
        let seen = Arc::new(tokio::sync::Notify::new());
        let done = seen.clone();
        let hook = Arc::new(move || done.notify_one());
        OBSERVER_BUSY_FOR_TESTS.lock().unwrap().insert(id, hook);
        assert!(attach());
        let limit = std::time::Duration::from_secs(10);
        let observed = tokio::time::timeout(limit, seen.notified()).await;
        OBSERVER_BUSY_FOR_TESTS.lock().unwrap().remove(&id);
        observed.expect("the attached source reaches the observer");
        assert_eq!(snapshot()[id.to_string()], asked);
        assert_eq!(supervisor.state()["reason"], "osc_question");
        supervisor.tick().await;
        assert_eq!(WAKES.load(Ordering::SeqCst), 1);
    });
}
