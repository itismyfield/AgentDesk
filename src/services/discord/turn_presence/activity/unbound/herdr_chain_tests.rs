use super::*;
use crate::services::discord::recovery_engine::herdr_reader::{
    ReconnectCounts, reconnect_counts, reconnect_restarted_herdr_with_shared,
};
use crate::services::discord::turn_presence::activity::tests::{BindingRoot, log_turn_source};
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::session_host;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, PANE};

const NONCE: &str = "0123456789abcdef0123456789abcdef";

async fn restart_pass(rig: &Rig, herdr: HerdrRig) -> ReconnectCounts {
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
            herdr.socket(),
            None,
        );
        let at = crate::config::session_hosts::herdr_endpoint(id).unwrap();
        let node = at.execution_node.as_str();
        let _registry = herdr.registry_as_on_this_thread(node, &at.key, &at.herdr_session);
        reconnect_restarted_herdr_with_shared(&shared, &ProviderKind::Claude);
        reconnect_counts()
    };
    let joined = tokio::task::spawn_blocking(|| std::thread::spawn(pass).join());
    joined.await.unwrap().unwrap()
}

async fn restarted(
    id: u64,
    reconnect: bool,
    closed: bool,
) -> (ReconnectCounts, &'static str, bool) {
    let mut rig = Rig::new_on(
        crate::services::discord::make_shared_data_for_tests_with_storage,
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
    let herdr = HerdrRig::start();
    let _hosts = crate::config::session_hosts::force_at_for_test(
        Some("test-node"),
        &[(id, "test-node")],
        herdr.socket(),
        None,
    );
    herdr.run_provider(&herdr.context(NONCE), false);
    herdr.show_panes(&[PANE]);
    let expected = herdr.expected(NONCE);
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
    std::fs::write(marker, session_host::HostKind::Herdr.as_str()).unwrap();
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    assert!(
        crate::services::tui_prompt_dedupe::herdr_claim_admission(&name, true).is_err(),
        "nothing admits the run before the pass"
    );
    let counts = match reconnect {
        true => restart_pass(&rig, herdr).await,
        false => ReconnectCounts::default(),
    };
    assert_eq!(
        crate::services::tui_prompt_dedupe::herdr_claim_admission(&name, true).is_ok(),
        reconnect,
    );
    let (reason, taken) = settle_and_take(&rig, (reconnect, closed)).await;
    (counts, reason, taken)
}

#[tokio::test(flavor = "current_thread")]
async fn a_restarted_herdr_channel_drains_its_queue_only_after_the_restart_pass_reconnects_it_pg() {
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

use crate::services::session_host::surface_policy::{
    ForcedRelation, Relation, force_relation_for_test,
};
use crate::services::tui_o::turn_mode::TestConfirmation;
use poise::serenity_prelude::ChannelId;

async fn retired_child(id: u64, named: bool) -> (Rig, ForcedRelation, TestConfirmation) {
    let parent = id + 1000;
    let mut rig = Rig::new_on(
        crate::services::discord::make_shared_data_for_tests_with_storage,
        parent,
        true,
        false,
    )
    .await;
    let child = ChannelId::new(id);
    crate::services::discord::session_runtime::remember_thread_parent_for_tests(child, rig.channel);
    rig.channel = child;
    let relation = force_relation_for_test(id, Relation::Child { parent });
    assert!(crate::config::session_hosts::herdr_endpoint(id).is_none());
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
    std::fs::write(host, "herdr").unwrap();
    if named {
        crate::services::discord::host_defer_gate::tests::map_channel(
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
async fn legacy_row_of_a_resolved_herdr_child_is_idle_once_it_ended_pg() {
    let unresolved = (Activity::Unknown, "session_identity_unresolved");
    let idle = (Activity::Idle, "no_session");
    for (id, named) in [(71_340_613, true), (71_340_615, false)] {
        let (rig, _relation, _turn) = retired_child(id, named).await;
        ended_markers(&rig.name());
        let host = marker_path(&rig.name(), "host_kind");
        for (status, marker, expected) in [
            ("turn_active", "tmux", unresolved),
            ("idle", "herdr", unresolved),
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
async fn idle_herdr_child_holds_on_the_next_tick_when_its_parent_becomes_unresolved_pg() {
    use crate::services::discord::turn_presence::supervisor::tests::LiveSupervisor;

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
async fn retired_nameless_herdr_child_recovers_its_logical_key_and_drains_pg() {
    assert_retired_child_drains(71_340_610, false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn retired_named_herdr_child_follows_its_parent_and_drains_pg() {
    assert_retired_child_drains(71_340_611, true).await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_ended_child_is_idle_after_its_parent_moves_to_another_engine_pg() {
    use crate::services::session_host::herdr_socket_rig_tests::PROVIDER;
    use crate::services::session_host::thread_host::{begin_switch, end_switch, reattach_route};
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};

    for (id, named) in [(71_340_617, false), (71_340_618, true)] {
        let (mut rig, _relation, _turn) = retired_child(id, named).await;
        let (herdr, core) = (HerdrRig::start(), FakeCore::start(HostKind::HerdrCore));
        let hosts = &mut rig.config.session_hosts;
        let (key, endpoint) = hosts.herdr.endpoints.iter_mut().next().unwrap();
        endpoint.socket_path = herdr.socket().into();
        let _registry = herdr.registry_as_on_this_thread("test-node", key, &endpoint.herdr_session);
        hosts.herdr_core = serde_json::from_value(serde_json::json!({"endpoints": {"here": {
            "execution_node": "test-node", "socket_path": core.socket()}}}))
        .unwrap();
        let _hosts = crate::config::session_hosts::force_config_for_test(&rig.config);
        seed_row_with(&rig, &rig.name(), Case::Retired, NONCE, |run| {
            run.expected = Some(herdr.expected(NONCE));
            run.location.as_mut().unwrap().pane_id = PANE.into();
        })
        .await;
        herdr.run_provider(&herdr.context(NONCE), false);
        let idle = (Activity::Idle, "no_session");
        let seen = async || {
            let now = tick(&rig).await;
            (now.activity, now.reason)
        };
        assert_eq!(seen().await, idle, "named={named} before the move");

        begin_switch(id + 1000, HostKind::HerdrCore, None);
        end_switch(id + 1000, true);
        assert_eq!(
            reattach_route(id).unwrap().endpoint.host,
            HostKind::HerdrCore
        );
        assert_eq!(
            seen().await,
            (Activity::Unknown, "session_identity_unresolved"),
            "named={named} while the old pane still runs"
        );
        herdr.show_panes(&[]);
        herdr.exists(PROVIDER, false);
        assert_ended_child_drains(&rig, ("moved", named)).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn retired_herdr_child_holds_on_policy_owner_endpoint_or_live_witness_pg() {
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
    std::fs::write(&host, "herdr").unwrap();
    let saved = reading().await;
    assert_eq!(saved.observed.activity, Activity::Idle);
    drop(relation);
    let unresolved = force_relation_for_test(id, Relation::Unresolved);
    assert_eq!(saved.publish_if_current(|| ()).await, None);
    check("unresolved parent").await;
    drop(unresolved);
    let peer = id + 2000;
    let _hosts =
        crate::config::session_hosts::force_for_test(Some("test-node"), &[(peer, "test-node")]);
    let _wrong_parent = force_relation_for_test(id, Relation::Child { parent: peer });
    check("mismatched parent").await;
    assert!(!settle_and_take(&rig, "mismatched parent").await.1);
    crate::services::discord::host_defer_gate::tests::map_channel(
        &rig.shared,
        rig.channel,
        &format!("s1e-{id}"),
    )
    .await;
    assert_eq!(
        reading().await.notice_observation().hold_leaf,
        Some("herdr_owner_mismatch")
    );
}

use crate::services::discord::turn_presence::supervisor::tests::LiveSupervisor;
use crate::services::session_host::herdr_registry_for_test::ForcedRegistry;
use crate::services::session_host::herdr_socket_rig_tests::{PROVIDER, SHELL};
use std::path::{Path, PathBuf};

#[test]
fn a_live_pane_whose_row_is_gone_holds_until_only_its_shell_is_left_pg() {
    let id = 71_340_450;
    presence_runtime(id).block_on(rowless_pane_holds_until_its_shell_is_left(id, "1"));
}

#[test]
fn a_live_pane_in_a_tab_named_with_a_hash_holds_until_only_its_shell_is_left_pg() {
    let id = 71_340_451;
    presence_runtime(id).block_on(rowless_pane_holds_until_its_shell_is_left(id, "fix #8959"));
}

#[test]
fn another_channels_provider_in_a_channels_workspace_leaves_it_without_a_session_pg() {
    let id = 71_340_452;
    presence_runtime(id).block_on(async {
        let (rig, _herdr, _registry, _turn) =
            rowless_pane(id, "fix #8959", id + 1, |_, own| own).await;
        let supervisor = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, id);
        supervisor.tick().await;
        assert_eq!(supervisor.state()["reason"], "no_session");
    });
}

#[test]
fn a_provider_whose_named_context_is_unreadable_holds_its_channel_pg() {
    let named: [(u64, fn(&Path, PathBuf) -> PathBuf); 2] = [
        (71_340_453, |_, _| PathBuf::new()),
        (71_340_454, |root, own| {
            let alias = root.join("alias");
            std::os::unix::fs::symlink(root, &alias).unwrap();
            alias.join(own.strip_prefix(root).unwrap())
        }),
    ];
    let reasons = named.map(|(id, named)| {
        presence_runtime(id).block_on(async {
            let (rig, _herdr, _registry, _turn) = rowless_pane(id, "1", id, named).await;
            let supervisor = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, id);
            supervisor.tick().await;
            supervisor.state()["reason"].clone()
        })
    });
    assert_eq!(reasons, ["session_identity_unresolved"; 2]);
}

async fn rowless_pane(
    id: u64,
    tab: &str,
    runner: u64,
    named: impl FnOnce(&Path, PathBuf) -> PathBuf,
) -> (Rig, HerdrRig, ForcedRegistry, TestConfirmation) {
    use crate::services::session_host::herdr::pane_probe::test_support::{FakeOs, env_naming};
    let make = crate::services::discord::make_shared_data_for_tests_with_storage;
    let rig = Rig::new_on(make, id, true, false).await;
    rig.shared.core.lock().await.sessions.remove(&rig.channel);
    unname(&rig, id);
    let herdr = HerdrRig::start();
    let launched_for = |nonce: &str, channel: u64| {
        let context = herdr.context(nonce);
        let mut launch: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&context).unwrap()).unwrap();
        launch["channel_id"] = channel.into();
        std::fs::write(&context, serde_json::to_vec(&launch).unwrap()).unwrap();
        context
    };
    let mut context = launched_for(NONCE, id);
    if runner != id {
        context = launched_for("abcdef0123456789abcdef0123456789", runner);
    }
    let context = named(rig.root.path(), context);
    let snapshot = serde_json::json!({"version": "0.9.3", "protocol": 22, "layouts": [], "agents": [],
        "workspaces": [{"workspace_id": "w1", "label": format!("before-rename#{NONCE}"),
            "pane_count": 1, "tab_count": 1}],
        "tabs": [{"workspace_id": "w1", "tab_id": "w1:1", "label": tab, "pane_count": 1}],
        "panes": [{"pane_id": PANE, "terminal_id": "t1", "workspace_id": "w1", "tab_id": "w1:1",
            "focused": false, "agent_status": "idle", "revision": 7}]});
    herdr.answer(
        "session.snapshot",
        serde_json::json!({"type": "session_snapshot", "snapshot": snapshot}),
    );
    let at = crate::config::session_hosts::herdr_endpoint(id).unwrap();
    let endpoint = session_host::HerdrEndpoint::new_for_test(
        &at.execution_node,
        &at.key,
        herdr.socket(),
        &at.herdr_session,
    )
    .unwrap();
    let registry = herdr.policy_registry_on_this_thread(endpoint, |mut host| {
        let os = FakeOs::launched(env_naming(&context));
        host.set_process_os_for_test(Box::new(os), std::time::Duration::ZERO);
        host
    });
    (rig, herdr, registry, TestConfirmation::new(id))
}

async fn rowless_pane_holds_until_its_shell_is_left(id: u64, tab: &str) {
    let (rig, herdr, _registry, _turn) = rowless_pane(id, tab, id, |_, own| own).await;
    let supervisor = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, id);
    let now = tokio::time::Instant::now();
    supervisor.tick_at(now).await;
    assert_eq!(supervisor.state()["reason"], "session_identity_unresolved");
    let next = now + LiveSupervisor::SUPERVISOR_TICK;
    supervisor.tick_at(next).await;
    assert_eq!(supervisor.state()["reason"], "session_identity_unresolved");
    herdr.foreground(&[SHELL]);
    let shell_only = next + LiveSupervisor::SUPERVISOR_TICK;
    supervisor.tick_at(shell_only).await;
    assert_eq!(supervisor.state()["reason"], "no_session");
    herdr.foreground(&[PROVIDER]);
    let running_again = shell_only + LiveSupervisor::SUPERVISOR_TICK;
    supervisor.tick_at(running_again).await;
    assert_eq!(supervisor.state()["reason"], "session_identity_unresolved");
    herdr.foreground(&[SHELL]);
    drop(supervisor);
    assert_eq!(settle_and_take(&rig, "shell").await, ("no_session", true));
}
