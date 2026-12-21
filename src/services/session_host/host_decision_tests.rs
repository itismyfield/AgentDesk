use super::*;
use crate::config::session_hosts::force_for_test as force_hosts;
use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
use crate::services::session_host::thread_host;

fn held(decision: &HostDecision) -> bool {
    matches!(decision, HostDecision::Hold(_))
}

// A caller holding a legacy `host:tmux` key decides a thread by that key without a token, the
// provider read from the key; a thread with no row at all is no execution, a failed probe holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_legacy_key_in_hand_and_a_rowless_thread_decide_without_a_token_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child, gone) = (8_118_450, 8_118_451, 8_118_452);
    let _hosts = force_hosts(Some("test-node"), &[(parent, "test-node")]);
    let _child = force_relation_for_test(child, Relation::Child { parent });
    let _gone = force_relation_for_test(gone, Relation::Child { parent });
    let (legacy, tmux) = (
        "test-node:AgentDesk-claude-s1b-legacy",
        "AgentDesk-claude-s1b-legacy",
    );
    sqlx::query(
        "INSERT INTO sessions (session_key, status, thread_channel_id) VALUES ($1, 'idle', $2)",
    )
    .bind(legacy)
    .bind(child.to_string())
    .execute(&pool)
    .await
    .unwrap();
    force_presence_for_test(tmux, SessionPresence::Present);
    let keyed = host_decision_for_key(Some(&pool), legacy, None, child).await;
    assert_eq!(keyed, HostDecision::Tmux, "the key finds the legacy row");
    assert_eq!(
        host_decision_for_rows(&pool, child).await,
        HostDecision::Tmux
    );
    assert_eq!(
        host_decision_for_rows(&pool, gone).await,
        HostDecision::Tmux,
        "no row"
    );
    force_presence_for_test(tmux, SessionPresence::ProbeFailed);
    assert!(held(
        &host_decision_for_key(Some(&pool), legacy, None, child).await
    ));
    assert!(held(&host_decision_for_rows(&pool, child).await));
    pool.close().await;
    assert!(
        held(&host_decision_for_rows(&pool, gone).await),
        "a failed read holds"
    );
    db.drop().await;
}

#[tokio::test]
async fn thread_launch_decision_table_pg() {
    use super::super::test_support::InjectedPresenceGuard;
    use super::super::thread_host::{Execution, NextHost, next_host};
    use super::super::thread_launch::HerdrLaunchKind;
    use crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN;
    use HostPresence::{Missing, Present, ProbeFailed};

    #[derive(Debug, PartialEq, Eq)]
    enum Answer {
        Fresh,
        ChildFresh,
        Bound,
        Tmux,
        Hold,
    }
    use Answer::*;

    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (herdr_parent, tmux_parent) = (8_118_470, 8_118_480);
    let _hosts = force_hosts(Some("test-node"), &[(herdr_parent, "test-node")]);
    let endpoint = crate::config::session_hosts::herdr_endpoint(herdr_parent).unwrap();
    let classify = |decision| match decision {
        ThreadLaunch::Tmux => Tmux,
        ThreadLaunch::Hold(_) => Hold,
        ThreadLaunch::Herdr {
            endpoint: selected,
            kind,
        } => {
            assert_eq!(selected, endpoint);
            match kind {
                HerdrLaunchKind::Fresh => Fresh,
                HerdrLaunchKind::ChildFresh => ChildFresh,
                HerdrLaunchKind::Bound => Bound,
            }
        }
    };
    // The nested option distinguishes a missing row from a row with SQL NULL.
    let cases = [
        ("NewThread", None, None, Missing, Tmux),
        ("FreshAfterKill", Some(None), None, Missing, Tmux),
        ("ResumeTmux", Some(Some("tmux-id")), None, Missing, Tmux),
        ("LiveTmuxNoSel", Some(None), None, Present, Tmux),
        ("TmuxParentThread", None, None, Missing, Tmux),
        (
            "RetiredNative",
            Some(Some("native-id")),
            Some(HostedState::Retired),
            Missing,
            Tmux,
        ),
        (
            "RetiredMismatch",
            Some(Some("native-id")),
            Some(HostedState::Retired),
            Missing,
            Hold,
        ),
        #[cfg(unix)]
        (
            "RetiredReturned",
            Some(Some("tmux-id")),
            Some(HostedState::Retired),
            Missing,
            Tmux,
        ),
        ("ProbeFailed", Some(None), None, ProbeFailed, Hold),
        (
            "Pending",
            Some(None),
            Some(HostedState::Pending),
            Missing,
            Fresh,
        ),
        #[cfg(unix)]
        (
            "Bound",
            Some(None),
            Some(HostedState::Bound),
            ProbeFailed,
            Bound,
        ),
        ("Unread", None, None, Missing, Hold),
    ];
    let provider = ProviderKind::Claude;
    let unknown = 8_118_489;
    let unresolved = force_relation_for_test(unknown, Relation::Unresolved);
    for query in [ThreadLaunchQuery::Turn, ThreadLaunchQuery::Bootstrap] {
        let facts = ThreadLaunchFacts::new(unknown, query);
        assert_eq!(
            facts.judge(&provider),
            ThreadLaunch::Hold(HoldReason::RelationUnresolved),
        );
    }
    drop(unresolved);
    for (i, (entry, row_selector, state, presence, want)) in cases.into_iter().enumerate() {
        let channel = 8_118_490 + i as u64;
        let parent = if entry == "TmuxParentThread" {
            tmux_parent
        } else {
            herdr_parent
        };
        let _relation = force_relation_for_test(channel, Relation::Child { parent });
        let name = format!("AgentDesk-claude-thread-launch-t{channel}");
        let key = format!("claude/{TOKEN}/test-node:{name}");
        let _presence = InjectedPresenceGuard::set(HostSessionRef::tmux(&name), presence);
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
            if entry == "RetiredMismatch" {
                placement.key = "other-endpoint".into();
            }
            set_up_launch_execution(&pool, &key, channel, &placement, nonce, state).await;
        }
        #[cfg(unix)]
        if entry == "RetiredReturned" {
            crate::services::session_host::record_tmux_host_marker(&name);
        }
        if entry == "Unread" {
            pool.close().await;
        }
        let row = turn_host::read_row(Some(&pool), Some(&key)).await;
        let facts = ThreadLaunchFacts::new(channel, ThreadLaunchQuery::Command)
            .with_observation(Some(&key), &row);
        let assert_same_host = async || {
            let actual = match facts.judge(&provider) {
                ThreadLaunch::Herdr { endpoint, .. } => HostDecision::herdr(endpoint),
                ThreadLaunch::Tmux => HostDecision::Tmux,
                ThreadLaunch::Hold(reason) => HostDecision::Hold(reason),
            };
            let base = host_decision_for_key(Some(&pool), &key, Some(&provider), channel).await;
            assert_eq!(actual, base, "{entry}");
        };
        assert_same_host().await;
        #[cfg(unix)]
        let rig = (want == Bound)
            .then(crate::services::session_host::herdr_socket_rig_tests::HerdrRig::start);
        #[cfg(unix)]
        let _registry = rig.as_ref().map(|rig| {
            rig.show_panes(&[]);
            rig.registry_as_on_this_thread(
                &endpoint.execution_node,
                &endpoint.key,
                &endpoint.socket_path,
                &endpoint.herdr_session,
            )
        });
        #[cfg(unix)]
        if let Some(rig) = &rig {
            assert_eq!(classify(facts.judge(&provider)), Hold);
            assert_same_host().await;
            rig.show_panes(&["pane-1"]);
        }
        assert_eq!(classify(facts.judge(&provider)), want, "{entry}");
        let turn = ThreadLaunchFacts::new(channel, ThreadLaunchQuery::Turn)
            .with_observation(Some(&key), &row);
        let turn_want = match entry {
            "NewThread" | "FreshAfterKill" | "RetiredNative" | "LiveTmuxNoSel" | "ResumeTmux"
            | "RetiredReturned" | "ProbeFailed" => &ChildFresh,
            _ => &want,
        };
        assert_eq!(&classify(turn.judge(&provider)), turn_want, "{entry}");
        if entry == "NewThread" {
            assert_eq!(classify(turn.judge(&ProviderKind::Antigravity)), Tmux);
        }
        assert!(
            !thread_host::next_is_herdr(channel),
            "{entry} before any cached judgement"
        );

        if matches!(entry, "NewThread" | "TmuxParentThread") {
            for kind in [
                ProviderKind::Claude,
                ProviderKind::Codex,
                ProviderKind::Antigravity,
            ] {
                assert!(
                    admits_thread_bootstrap(Some(&pool), TOKEN, &kind, channel).await,
                    "{entry} {kind:?}"
                );
            }
        } else {
            assert_eq!(
                admits_thread_bootstrap(Some(&pool), TOKEN, &provider, channel).await,
                want == Tmux,
                "{entry}"
            );
        }
        assert_eq!(
            input_runs_herdr(Some(&pool), TOKEN, &provider, channel).await,
            matches!(want, Bound | Fresh | ChildFresh) && row_selector.is_some(),
            "{entry}",
        );

        if entry == "ProbeFailed" {
            let observation =
                turn_host::for_observation(Some(&pool), &provider, channel, Some(&key));
            let turn = turn_host::for_turn(Some(&pool), &provider, channel, Some(&key));
            assert!(matches!(observation.await, turn_host::TurnHost::Refused(_)));
            assert!(matches!(turn.await, turn_host::TurnHost::Refused(_)));
            assert_eq!(
                facts.judge(&provider),
                ThreadLaunch::Hold(HoldReason::Execution("tmux probe failed".into())),
            );
        }

        if entry == "NewThread" {
            // The synchronous caller receives the last judged execution as a separate input.
            let mut other = endpoint.clone();
            other.key = "other-endpoint".into();
            assert_eq!(
                next_host(channel, &Execution::Herdr(endpoint.clone())),
                NextHost::Herdr,
                "cached Herdr at the parent's endpoint"
            );
            assert_eq!(
                next_host(channel, &Execution::Herdr(other)),
                NextHost::Tmux,
                "cached Herdr at a different endpoint"
            );
        }
        if entry == "Unread" {
            let facts = ThreadLaunchFacts::new(herdr_parent, ThreadLaunchQuery::Command)
                .with_observation(Some(&key), &row);
            assert_eq!(classify(facts.judge(&provider)), Fresh, "own boot policy");
            assert_eq!(
                host_decision_for_key(Some(&pool), &key, Some(&provider), herdr_parent).await,
                HostDecision::herdr(endpoint.clone()),
            );
            assert!(thread_host::next_is_herdr(herdr_parent));
            assert!(!admits_thread_bootstrap(Some(&pool), TOKEN, &provider, herdr_parent).await);
        }
    }
    db.drop().await;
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
        test_support::{expected, location, owner, pending},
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
        install_pending_pg(pool, &observe().await, pending(&owner, nonce)).await,
        Ok(Written)
    );
    if state == HostedState::Pending {
        return;
    }
    let mut location = location("pane-1");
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
async fn codex_fresh_thread_denies_tmux_and_own_pending_stays_on_herdr_pg() {
    use super::super::test_support::InjectedPresenceGuard;
    use super::super::thread_launch::HerdrLaunchKind;
    use crate::db::dispatched_sessions::hosted_execution::{
        list_local_unplaced_pending_pg, test_support,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child, other) = (8118510, 8118511, 8118512);
    let _hosts = force_hosts(Some("test-node"), &[(parent, "test-node")]);
    let _child = force_relation_for_test(child, Relation::Child { parent });
    let _tmux_parent = force_relation_for_test(other, Relation::Child { parent: 8118513 });
    let provider = ProviderKind::Codex;
    let key = "codex/discord_0123456789abcdef/test-node:AgentDesk-codex-child";
    let owner = turn_host::expected_owner(&provider, child, Some(key)).unwrap();
    let _presence = InjectedPresenceGuard::set(
        HostSessionRef::tmux(&owner.logical_key),
        HostPresence::Missing,
    );
    let decide = async || {
        let row = turn_host::read_row(Some(&pool), Some(key)).await;
        ThreadLaunchFacts::new(child, ThreadLaunchQuery::Turn)
            .with_observation(Some(key), &row)
            .judge(&provider)
    };
    let fresh = decide().await;
    assert!(matches!(
        turn_host::for_turn(Some(&pool), &provider, other, Some(key)).await,
        turn_host::TurnHost::Tmux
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
        thread_host::Execution::Tmux
    );
    assert!(matches!(
        fresh,
        ThreadLaunch::Herdr {
            kind: HerdrLaunchKind::ChildFresh,
            ..
        }
    ));
    assert!(
        super::super::thread_launch::turn_tmux_create_permit(
            Some(&pool),
            &provider,
            child,
            Some(key)
        )
        .await
        .is_none()
    );
    sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,raw_provider_session_id) VALUES ($1,'codex','idle','discord_channel',$2,$3,'saved-codex-id')")
        .bind(key).bind(&owner.discord_token_hash).bind(child.to_string()).execute(&pool).await.unwrap();
    assert!(matches!(
        decide().await,
        ThreadLaunch::Herdr {
            kind: HerdrLaunchKind::ChildFresh,
            ..
        }
    ));
    let pending = test_support::pending(&owner, "pending-child");
    sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE session_key=$1")
        .bind(key)
        .bind(test_support::wire(&pending))
        .execute(&pool)
        .await
        .unwrap();
    let resume = decide().await;
    let listed = list_local_unplaced_pending_pg(&pool, "test-node")
        .await
        .unwrap();
    assert!(
        matches!(
            resume,
            ThreadLaunch::Herdr {
                kind: HerdrLaunchKind::Fresh,
                ..
            }
        ),
        "{fresh:?} {resume:?}"
    );
    assert_eq!(listed[0].session_key(), Some(key));
    pool.close().await;
    db.drop().await;
}
