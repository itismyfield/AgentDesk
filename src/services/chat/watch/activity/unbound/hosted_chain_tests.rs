use super::*;
use crate::services::chat::recovery::session_reader::{
    ReconnectCounts, reconnect_counts, reconnect_restarted_sessions_with_shared,
};
use crate::services::chat::watch::activity::tests::{BindingRoot, log_turn_source};
use crate::services::chat::watch::activity::unbound::live::fixture_tests::Rig;
use crate::services::session_host;
use crate::services::session_host::session_fixture_tests::{PANE, SessionFixture};

const NONCE: &str = "0123456789abcdef0123456789abcdef";

async fn restart_pass(rig: &Rig, hosted: SessionFixture) -> ReconnectCounts {
    let id = rig.channel.get();
    let shared = rig.shared.clone();
    let root = rig.root.path().to_owned();
    let runtime = tokio::runtime::Handle::current();
    let pass = move || {
        let _runtime = runtime.enter();
        let _binding = BindingRoot::enter(&root);
        let _hosts = crate::config::session_hosts::force_at_for_test(
            Some("test-node"),
            &[(id, "test-node")],
            hosted.socket(),
            None,
        )
        .with_screen();

        reconnect_restarted_sessions_with_shared(&shared, &ProviderKind::Claude);
        reconnect_counts()
    };
    use crate::test_support::wait::{WAIT_CAP, join_within};
    tokio::task::spawn_blocking(|| join_within(std::thread::spawn(pass), WAIT_CAP))
        .await
        .unwrap()
}

async fn restarted(
    id: u64,
    reconnect: bool,
    closed: bool,
) -> (ReconnectCounts, &'static str, bool) {
    let mut rig = Rig::new_on(
        crate::services::chat::make_shared_data_for_tests_with_storage,
        id,
        true,
        false,
    )
    .await;
    Arc::get_mut(&mut rig.shared)
        .unwrap()
        .restart
        .current_generation = 1;
    rig.shared.core.lock().await.sessions.remove(&rig.channel);
    let provider = ProviderKind::Claude;
    let name = provider.build_tmux_session_name(&format!("s1e-{id}"));
    let hosted = SessionFixture::start();
    let _hosts = crate::config::session_hosts::force_at_for_test(
        Some("test-node"),
        &[(id, "test-node")],
        hosted.socket(),
        None,
    )
    .with_screen();
    let expected = hosted.expected(NONCE);
    seed_row_with(&rig, &name, Case::Admitted, NONCE, |execution| {
        execution.location.as_mut().unwrap().pane_id = PANE.into();
        execution.expected = Some(expected);
    })
    .await;
    let path = rig.root.path().join("parent.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    writeln!(
        file,
        r#"{{"type":"user","uuid":"a","message":{{"content":"turn"}}}}"#
    )
    .unwrap();
    if closed {
        writeln!(file, r#"{{"type":"system","subtype":"turn_duration"}}"#).unwrap();
    }
    log_turn_source(&provider, id, &name, NONCE, &path);
    let marker = session_host::session_temp_path(&name, "host_kind");
    std::fs::write(marker, session_host::HostKind::HerdrCore.as_str()).unwrap();
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    assert!(
        crate::services::tui_prompt_dedupe::hosted_claim_admission(&name, true).is_err(),
        "nothing admits the run before the pass"
    );
    let counts = match reconnect {
        true => restart_pass(&rig, hosted).await,
        false => ReconnectCounts::default(),
    };
    assert_eq!(
        crate::services::tui_prompt_dedupe::hosted_claim_admission(&name, true).is_ok(),
        reconnect,
    );
    let (reason, taken) = settle_and_take(&rig, (reconnect, closed)).await;
    (counts, reason, taken)
}

#[tokio::test(flavor = "current_thread")]
async fn a_restarted_hosted_channel_drains_its_queue_only_after_the_restart_pass_reconnects_it_pg()
{
    let published = ReconnectCounts {
        channels: 1,
        published: 1,
        ..ReconnectCounts::default()
    };
    let none = ReconnectCounts::default();
    let cases = [
        (true, true, (published, "closed", true)),
        (false, true, (none, "session_identity_unresolved", false)),
        (true, false, (published, "open", false)),
    ];
    let mut wrong = Vec::new();
    for (index, (reconnect, closed, expected)) in cases.into_iter().enumerate() {
        let observed = restarted(71_340_200 + index as u64, reconnect, closed).await;
        if observed != expected {
            wrong.push((reconnect, closed, observed));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

use crate::domain::ids::ChannelId;
use crate::services::session_host::surface_policy::{
    ForcedRelation, Relation, force_relation_for_test,
};
use crate::services::tui_o::turn_mode::TestConfirmation;

async fn retired_child(id: u64, named: bool) -> (Rig, ForcedRelation, TestConfirmation) {
    let parent = id + 1000;
    let mut rig = Rig::new_on(
        crate::services::chat::make_shared_data_for_tests_with_storage,
        parent,
        true,
        false,
    )
    .await;
    let child = ChannelId::new(id);
    crate::services::chat::session_runtime::remember_thread_parent_for_tests(child, rig.channel);
    rig.channel = child;
    let relation = force_relation_for_test(id, Relation::Child { parent });
    assert!(crate::config::session_hosts::core_endpoint(id).is_none());
    let turn = TestConfirmation::new(id);
    let name = rig.name();
    rig.history(&name);
    seed_row_with(&rig, &name, Case::Retired, "old", |_| {}).await;
    let result = sqlx::query("UPDATE sessions SET status = 'disconnected' WHERE channel_id = $1")
        .bind(id.to_string())
        .execute(rig.shared.pg_pool.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(result.rows_affected(), 1);
    let host = marker_path(&name, "host_kind");
    std::fs::create_dir_all(host.parent().unwrap()).unwrap();
    std::fs::write(host, "herdr_core").unwrap();
    if named {
        crate::services::chat::host_defer_gate::tests::map_channel(
            &rig.shared,
            child,
            &format!("s1e-{id}"),
        )
        .await;
    }
    assert_eq!(
        rig.shared.core.lock().await.sessions.contains_key(&child),
        named
    );
    (rig, relation, turn)
}

async fn assert_retired_child_drains(id: u64, named: bool) {
    let (rig, _relation, _turn) = retired_child(id, named).await;
    assert_ended_child_drains(&rig, named).await;
}

async fn assert_ended_child_drains(rig: &Rig, label: impl std::fmt::Debug) {
    let reading = reading_now(&rig.shared, &ProviderKind::Claude, rig.channel).await;
    assert_eq!(
        (reading.observed.activity, reading.observed.reason),
        (Activity::Idle, "no_session")
    );
    assert_eq!(reading.notice_observation().hold_leaf, None);
    assert_eq!(reading.publish_if_current(|| ()).await, Some(()));
    assert_eq!(settle_and_take(rig, label).await, ("no_session", true));
}

#[tokio::test(flavor = "current_thread")]
async fn legacy_row_of_a_resolved_hosted_child_is_idle_once_it_ended_pg() {
    let unresolved = (Activity::Unknown, "session_identity_unresolved");
    let idle = (Activity::Idle, "no_session");
    for (id, named) in [(71_340_613, true), (71_340_615, false)] {
        let (rig, _relation, _turn) = retired_child(id, named).await;
        ended_markers(&rig.name());
        let host = marker_path(&rig.name(), "host_kind");
        for (status, marker, expected) in [
            ("turn_active", "tmux", unresolved),
            ("idle", "herdr_core", unresolved),
            ("idle", "process", unresolved),
            ("disconnected", "tmux", idle),
            ("aborted", "", idle),
            ("idle", "tmux", idle),
        ] {
            let changed = sqlx::query(
                "UPDATE sessions SET hosted_execution = NULL, status = $2,
                        thread_channel_id = channel_id WHERE channel_id = $1",
            )
            .bind(id.to_string())
            .bind(status)
            .execute(rig.pool())
            .await
            .unwrap();
            assert_eq!(changed.rows_affected(), 1);
            if marker.is_empty() {
                let _ = std::fs::remove_file(&host);
                assert!(!host.exists());
            } else {
                std::fs::write(&host, marker).unwrap();
            }
            let observed = tick(&rig).await;
            assert_eq!(
                (observed.activity, observed.reason),
                expected,
                "named={named} status={status} marker={marker}"
            );
        }
        assert_ended_child_drains(&rig, ("legacy", named)).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn idle_hosted_child_holds_on_the_next_tick_when_its_parent_becomes_unresolved_pg() {
    use crate::services::chat::watch::supervisor::tests::LiveSupervisor;

    let id = 71_340_616;
    let (rig, relation, _turn) = retired_child(id, true).await;
    let worker = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, id);
    let initial = tokio::time::Instant::now();
    worker.tick_at(initial).await;
    assert_eq!(worker.state()["activity"], "idle");

    drop(relation);
    let _unresolved = force_relation_for_test(id, Relation::Unresolved);
    worker
        .tick_at(initial + LiveSupervisor::SUPERVISOR_TICK)
        .await;
    assert_eq!(worker.state()["reason"], "session_identity_unresolved");
}

#[tokio::test(flavor = "current_thread")]
async fn retired_nameless_hosted_child_recovers_its_logical_key_and_drains_pg() {
    assert_retired_child_drains(71_340_610, false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn retired_named_hosted_child_follows_its_parent_and_drains_pg() {
    assert_retired_child_drains(71_340_611, true).await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_ended_child_is_idle_after_its_parent_moves_to_another_engine_pg() {
    use crate::services::session_host::thread_host::{begin_switch, end_switch, reattach_route};
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};

    for (id, named) in [(71_340_617, false), (71_340_618, true)] {
        let (mut rig, _relation, _turn) = retired_child(id, named).await;
        let (hosted, core) = (SessionFixture::start(), FakeCore::start(HostKind::Rex));
        let hosts = &mut rig.config.session_hosts;
        let (_key, endpoint) = hosts.herdr_core.endpoints.iter_mut().next().unwrap();
        endpoint.socket_path = hosted.socket().into();
        hosts.rex = serde_json::from_value(serde_json::json!({"endpoints": {"here": {
            "execution_node": "test-node", "socket_path": core.socket()}}}))
        .unwrap();
        let _hosts = crate::config::session_hosts::force_config_for_test(&rig.config).with_screen();
        seed_row_with(&rig, &rig.name(), Case::Retired, NONCE, |run| {
            run.expected = Some(hosted.expected(NONCE));
            run.location.as_mut().unwrap().pane_id = PANE.into();
        })
        .await;
        let idle = (Activity::Idle, "no_session");
        let seen = async || {
            let now = tick(&rig).await;
            (now.activity, now.reason)
        };
        assert_eq!(seen().await, idle, "named={named} before the move");

        begin_switch(id + 1000, HostKind::Rex, None);
        end_switch(id + 1000, true);
        assert_eq!(reattach_route(id).unwrap().endpoint.host, HostKind::Rex);
        assert_eq!(
            seen().await,
            (Activity::Unknown, "session_identity_unresolved"),
            "named={named} while the old pane still runs"
        );
        hosted.end();
        assert_ended_child_drains(&rig, ("moved", named)).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn retired_hosted_child_holds_on_policy_owner_endpoint_or_live_witness_pg() {
    for (id, named) in [(71_340_612, false), (71_340_614, true)] {
        Box::pin(assert_retired_child_holds(id, named)).await;
    }
}

async fn assert_retired_child_holds(id: u64, named: bool) {
    let (rig, relation, _turn) = retired_child(id, named).await;
    let name = rig.name();
    let provider = ProviderKind::Claude;
    let reading = || reading_now(&rig.shared, &provider, rig.channel);
    let check = async |label: &str| {
        let stalled = reading().await.observed;
        assert_eq!(
            (stalled.activity, stalled.reason),
            (Activity::Unknown, "session_identity_unresolved"),
            "{label}"
        );
    };
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let key = adk_session::build_namespaced_session_key(&rig.shared.token_hash, &provider, &name);
    let record: serde_json::Value =
        sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE session_key = $1")
            .bind(&key)
            .fetch_one(pool)
            .await
            .unwrap();
    let write = async |value: &serde_json::Value| {
        assert_eq!(
            sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE session_key = $1")
                .bind(&key)
                .bind(value)
                .execute(pool)
                .await
                .unwrap()
                .rows_affected(),
            1
        );
    };
    for (field, value) in [
        ("/state", "bound"),
        ("/owner/owner_node", "other-node"),
        ("/owner/runtime_root", "/other"),
        ("/location/endpoint_config_key", "other-endpoint"),
    ] {
        let mut changed = record.clone();
        *changed.pointer_mut(field).unwrap() = value.into();
        if field == "/owner/runtime_root" {
            changed["source_ref"]["runtime_root"] = value.into();
        }
        write(&changed).await;
        check(field).await;
    }
    write(&record).await;
    let marker = marker_path(
        &name,
        crate::services::tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT,
    );
    std::fs::write(&marker, "claude_tui").unwrap();
    check("runtime_kind").await;
    std::fs::remove_file(marker).unwrap();
    let host = marker_path(&name, "host_kind");
    std::fs::write(&host, "process").unwrap();
    check("host_kind").await;
    std::fs::write(&host, "herdr_core").unwrap();
    let saved = reading().await;
    assert_eq!(saved.observed.activity, Activity::Idle);
    drop(relation);
    let unresolved = force_relation_for_test(id, Relation::Unresolved);
    assert_eq!(saved.publish_if_current(|| ()).await, None);
    check("unresolved parent").await;
    drop(unresolved);
    let peer = id + 2000;
    let _hosts =
        crate::config::session_hosts::force_for_test(Some("test-node"), &[(peer, "test-node")])
            .with_screen();
    let _wrong_parent = force_relation_for_test(id, Relation::Child { parent: peer });
    check("mismatched parent").await;
    assert!(!settle_and_take(&rig, "mismatched parent").await.1);
    crate::services::chat::host_defer_gate::tests::map_channel(
        &rig.shared,
        rig.channel,
        &format!("s1e-{id}"),
    )
    .await;
    assert_eq!(
        reading().await.notice_observation().hold_leaf,
        Some("hosted_owner_mismatch")
    );
}
