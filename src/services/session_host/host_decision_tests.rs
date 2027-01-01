use super::*;
use crate::config::session_hosts::force_for_test as force_hosts;
use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
use crate::services::session_host::thread_host;

#[tokio::test(flavor = "multi_thread")]
async fn a_legacy_key_in_hand_decides_without_a_token_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (8_118_450, 8_118_451);
    let _hosts = force_hosts(Some("test-node"), &[(parent, "test-node")]);
    let _child = force_relation_for_test(child, Relation::Child { parent });
    let legacy = "test-node:AgentDesk-claude-s1b-legacy";
    sqlx::query(
        "INSERT INTO sessions (session_key, status, thread_channel_id) VALUES ($1, 'idle', $2)",
    )
    .bind(legacy)
    .bind(child.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let endpoint =
        HostDecision::hosted(crate::config::session_hosts::core_endpoint(parent).unwrap());
    assert_eq!(
        host_decision_for_key(Some(&pool), legacy, None, child).await,
        endpoint
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_relayed_channel_moved_to_a_node_without_a_terminal_host_still_routes_commands() {
    use crate::domain::host_observation::HostKind;
    use thread_host::{Mode, begin_move, end_switch, observe_home};
    let (relayed, unselected) = (8_118_520, 8_118_521);
    let _hosts = force_hosts(Some("mac"), &[(relayed, "mac"), (unselected, "mac")]).with_screen();
    begin_move(relayed, HostKind::HerdrCore, None, Some(Mode::Stream));
    end_switch(relayed, true);
    for channel in [relayed, unselected] {
        observe_home(channel, "codex", 1, Some("win".into()));
    }
    let decide = |channel| host_decision(None, None, Some(&ProviderKind::Codex), channel);
    assert_eq!(decide(relayed).await, HostDecision::Unconfigured);
    {
        use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
        use crate::services::tui_o::{cutover, ownership::execution::tests::fresh_permit};
        let child = 8_118_522;
        let _boot = cutover::test_override::force_channels(&[(relayed, ClaudeTui)]);
        let _child = force_relation_for_test(child, Relation::Child { parent: relayed });
        let boot = cutover::boot_snapshot().unwrap();
        boot.observe_for(
            "codex",
            child,
            Ok(Some(fresh_permit("codex", child, "mac"))),
        );
        let lookup =
            |p| thread_host::reattach_route_for(child, p).map(|r| r.endpoint.execution_node);
        assert_eq!(lookup("codex").as_deref(), Some("mac"));
        assert_eq!(lookup("claude"), None);
        assert!(thread_host::reattach_route(child).is_none());
        boot.observe_for(
            "claude",
            child,
            Ok(Some(fresh_permit("claude", child, "mac"))),
        );
        boot.observe_for("codex", child, Ok(None));
        assert_eq!(lookup("codex"), None);
        assert!(thread_host::reattach_route(child).is_none());
    }
    let default = decide(unselected).await;
    if cfg!(windows) {
        assert_eq!(default, HostDecision::Unconfigured);
    } else {
        assert!(matches!(default, HostDecision::Hold(_)));
    }
}

#[tokio::test]
async fn thread_launch_decision_table_pg() {
    use super::super::thread_launch::HostedLaunchKind;
    use crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN;

    #[derive(Debug, PartialEq, Eq)]
    enum Answer {
        Fresh,
        ChildFresh,
        Bound,
        Hold,
        Unconfigured,
    }
    use Answer::*;

    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (hosted_parent, nonhosted_parent) = (8_118_470, 8_118_480);
    let _hosts = force_hosts(Some("test-node"), &[(hosted_parent, "test-node")]);
    let endpoint = crate::config::session_hosts::core_endpoint(hosted_parent).unwrap();
    let classify = |channel, decision| match decision {
        ThreadLaunch::Unconfigured => Unconfigured,
        ThreadLaunch::Hold(_) => Hold,
        ThreadLaunch::Hosted {
            endpoint: selected,
            kind,
        } => {
            assert_eq!(selected.host, endpoint.host);
            assert_eq!(selected.key, endpoint.key);
            assert_eq!(
                selected.session_name,
                crate::domain::provider::naming::build_hosted_session_name(channel)
            );
            match kind {
                HostedLaunchKind::Fresh => Fresh,
                HostedLaunchKind::ChildFresh => ChildFresh,
                HostedLaunchKind::Bound => Bound,
            }
        }
    };
    let cases = [
        ("NewThread", None, None, ChildFresh),
        ("FreshAfterKill", Some(None), None, ChildFresh),
        ("ResumeTmux", Some(Some("tmux-id")), None, ChildFresh),
        ("NonHostedParentThread", None, None, Unconfigured),
        (
            "RetiredNative",
            Some(Some("native-id")),
            Some(HostedState::Retired),
            ChildFresh,
        ),
        (
            "RetiredMismatch",
            Some(Some("native-id")),
            Some(HostedState::Retired),
            ChildFresh,
        ),
        ("Pending", Some(None), Some(HostedState::Pending), Fresh),
        ("Bound", Some(None), Some(HostedState::Bound), Bound),
        ("BoundMismatch", Some(None), Some(HostedState::Bound), Hold),
        ("Unread", None, None, Hold),
    ];
    let provider = ProviderKind::Claude;
    let unknown = 8_118_489;
    let unresolved = force_relation_for_test(unknown, Relation::Unresolved);
    assert_eq!(
        ThreadLaunchFacts::new(unknown, Some(&provider)).judge(&provider),
        ThreadLaunch::Hold(HoldReason::RelationUnresolved)
    );
    drop(unresolved);
    for (i, (entry, row_selector, state, want)) in cases.into_iter().enumerate() {
        let channel = 8_118_490 + i as u64;
        let parent = if entry == "NonHostedParentThread" {
            nonhosted_parent
        } else {
            hosted_parent
        };
        let _relation = force_relation_for_test(channel, Relation::Child { parent });
        let name = format!("AgentDesk-claude-thread-launch-t{channel}");
        let key = format!("claude/{TOKEN}/test-node:{name}");
        let nonce = "launch-nonce";
        if let Some(selector) = row_selector {
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id, claude_session_id)
                 VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)",
            )
            .bind(&key)
            .bind(TOKEN)
            .bind(channel.to_string())
            .bind(selector)
            .execute(&pool)
            .await
            .unwrap();
        }
        if let Some(state) = state {
            let mut placement = endpoint.clone();
            if matches!(entry, "RetiredMismatch" | "BoundMismatch") {
                placement.key = "other-endpoint".into();
            }
            set_up_launch_execution(&pool, &key, channel, &placement, nonce, state).await;
        }
        if entry == "Unread" {
            pool.close().await;
        }
        let row = turn_host::read_row(Some(&pool), Some(&key)).await;
        let facts = ThreadLaunchFacts::new(channel, Some(&provider)).with_observation(
            &provider,
            Some(&key),
            &row,
        );
        let assert_same_host = async || {
            let actual = match facts.judge(&provider) {
                ThreadLaunch::Hosted { endpoint, .. } => HostDecision::hosted(endpoint),
                ThreadLaunch::Unconfigured => HostDecision::Unconfigured,
                ThreadLaunch::Hold(reason) => HostDecision::Hold(reason),
            };
            let base = host_decision_for_key(Some(&pool), &key, Some(&provider), channel).await;
            assert_eq!(actual, base, "{entry}");
        };
        assert_eq!(classify(channel, facts.judge(&provider)), want, "{entry}");
        assert_same_host().await;
        let control = host_decision(Some(&pool), Some(TOKEN), Some(&provider), channel).await;
        assert_eq!(
            matches!(control, HostDecision::Hosted { .. }),
            matches!(want, ChildFresh | Fresh | Bound),
            "{entry}"
        );
        let observed =
            turn_host::for_observation(Some(&pool), &provider, channel, Some(&key)).await;
        assert_eq!(
            matches!(observed, turn_host::TurnHost::Hosted(_)),
            matches!(control, HostDecision::Hosted { .. }),
            "{entry}"
        );
        assert_eq!(
            admits_thread_bootstrap(Some(&pool), TOKEN, &provider, channel).await,
            want == ChildFresh,
            "{entry}"
        );
        if entry == "NewThread" {
            use crate::db::dispatched_sessions::hosted_execution::{external, test_support};
            let mut owner = test_support::owner(&channel.to_string());
            owner.logical_key = name;
            let mut tx = pool.begin().await.unwrap();
            external::register(
                &mut tx,
                &owner,
                &key,
                "/outside",
                "outside-session",
                async { Ok(()) },
            )
            .await
            .unwrap()
            .unwrap();
            tx.commit().await.unwrap();
            assert!(!admits_thread_bootstrap(Some(&pool), TOKEN, &provider, channel).await);
            external::request_release(&pool, &owner.channel_id)
                .await
                .unwrap()
                .unwrap();
            let saved = external::bound_cwd(&pool, channel, "claude", TOKEN)
                .await
                .unwrap();
            assert_eq!(saved.as_deref(), Some("/outside"));
            assert!(!admits_thread_bootstrap(Some(&pool), TOKEN, &provider, channel).await);
        }
        if entry == "Unread" {
            let facts = ThreadLaunchFacts::new(hosted_parent, Some(&provider)).with_observation(
                &provider,
                Some(&key),
                &row,
            );
            assert_eq!(
                classify(hosted_parent, facts.judge(&provider)),
                Fresh,
                "own boot policy"
            );
            assert_eq!(
                host_decision_for_key(Some(&pool), &key, Some(&provider), hosted_parent).await,
                HostDecision::hosted(endpoint.clone()),
            );
            assert!(!admits_thread_bootstrap(Some(&pool), TOKEN, &provider, hosted_parent).await);
        }
    }
    db.drop().await;
}

fn launched_at(
    owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    nonce: &str,
    endpoint: &ChannelEndpoint,
) -> crate::db::dispatched_sessions::hosted_execution::HostedExecution {
    use crate::db::dispatched_sessions::hosted_execution::{HostedLaunch, test_support};
    let mut row = test_support::pending(owner, nonce);
    row.launch = Some(HostedLaunch {
        host: endpoint.host.as_str().into(),
        endpoint_config_key: endpoint.key.clone(),
        socket_addr: endpoint.socket_path.display().to_string(),
        model: None,
        effort: None,
    });
    row
}

async fn set_up_launch_execution(
    pool: &PgPool,
    key: &str,
    channel: u64,
    endpoint: &ChannelEndpoint,
    nonce: &str,
    state: HostedState,
) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome::Written,
        bind_pg, install_pending_pg, record_launch_evidence_pg, retire_pg,
        test_support::{expected, location, owner},
    };

    let observe = async || {
        turn_host::read_row(Some(pool), Some(key))
            .await
            .unwrap()
            .unwrap()
    };
    let mut owner = owner(&channel.to_string());
    owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
    owner.logical_key = crate::domain::session_identity::tmux_name_from_session_key(key).unwrap();
    assert_eq!(
        install_pending_pg(pool, &observe().await, launched_at(&owner, nonce, endpoint)).await,
        Ok(Written)
    );
    if state == HostedState::Pending {
        return;
    }
    let mut location = location("t0");
    location.host = endpoint.host.as_str().into();
    if endpoint.key != "other-endpoint" {
        location.named_session =
            crate::domain::provider::naming::build_hosted_session_name(channel);
    }
    location.endpoint_config_key.clone_from(&endpoint.key);
    location.socket_addr = endpoint.socket_path.display().to_string();
    assert_eq!(
        record_launch_evidence_pg(
            pool,
            &observe().await,
            &owner,
            nonce,
            location,
            expected(nonce, 100)
        )
        .await,
        Ok(Written)
    );
    assert_eq!(
        bind_pg(pool, &observe().await, &owner, nonce).await,
        Ok(Written)
    );
    if state == HostedState::Retired {
        assert_eq!(
            retire_pg(pool, &observe().await, &owner, nonce).await,
            Ok(Written)
        );
    }
}

#[tokio::test]
async fn codex_fresh_thread_denies_tmux_and_own_pending_stays_on_hosted_pg() {
    use super::super::thread_launch::HostedLaunchKind;
    use crate::db::dispatched_sessions::hosted_execution::{list_local_unplaced_pg, test_support};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child, other) = (8118510, 8118511, 8118512);
    let _hosts = force_hosts(Some("test-node"), &[(parent, "test-node")]);
    let _child = force_relation_for_test(child, Relation::Child { parent });
    let _nonhosted_parent = force_relation_for_test(other, Relation::Child { parent: 8118513 });
    let provider = ProviderKind::Codex;
    let key = "codex/discord_0123456789abcdef/test-node:AgentDesk-codex-child";
    let owner = turn_host::expected_owner(&provider, child, Some(key)).unwrap();
    let decide = async || {
        let row = turn_host::read_row(Some(&pool), Some(key)).await;
        ThreadLaunchFacts::new(child, Some(&provider))
            .with_observation(&provider, Some(key), &row)
            .judge(&provider)
    };
    let fresh = decide().await;
    assert!(matches!(
        turn_host::for_turn(Some(&pool), &provider, other, Some(key)).await,
        turn_host::TurnHost::Refused(_)
    ));
    let route = thread_host::reattach_route(child).unwrap();
    assert!(thread_host::record_reconnected(
        child,
        &ProviderKind::Claude,
        route
    ));
    thread_host::record_judged(child, &provider, Some(false));
    assert!(
        thread_host::execution_for(child, &ProviderKind::Claude)
            .endpoint()
            .is_some()
    );
    assert_eq!(
        thread_host::execution_for(child, &provider),
        thread_host::Execution::Unknown
    );
    assert!(matches!(
        fresh,
        ThreadLaunch::Hosted {
            kind: HostedLaunchKind::ChildFresh,
            ..
        }
    ));
    sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,raw_provider_session_id) VALUES ($1,'codex','idle','discord_channel',$2,$3,'saved-codex-id')")
        .bind(key).bind(&owner.discord_token_hash).bind(child.to_string()).execute(&pool).await.unwrap();
    assert!(matches!(
        decide().await,
        ThreadLaunch::Hosted {
            kind: HostedLaunchKind::ChildFresh,
            ..
        }
    ));
    let pending = launched_at(
        &owner,
        "pending-child",
        &crate::config::session_hosts::core_endpoint(parent).unwrap(),
    );
    sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE session_key=$1")
        .bind(key)
        .bind(test_support::wire(&pending))
        .execute(&pool)
        .await
        .unwrap();
    let resume = decide().await;
    let listed = list_local_unplaced_pg(&pool, "test-node", "pending")
        .await
        .unwrap();
    assert!(
        matches!(
            resume,
            ThreadLaunch::Hosted {
                kind: HostedLaunchKind::Fresh,
                ..
            }
        ),
        "{fresh:?} {resume:?}"
    );
    assert_eq!(listed[0].session_key(), Some(key));
    pool.close().await;
    db.drop().await;
}
