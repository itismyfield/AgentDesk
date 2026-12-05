use super::*;
use crate::config::session_hosts::force_for_test as force_hosts;
use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

fn held(decision: &HostDecision) -> bool {
    matches!(decision, HostDecision::Hold(_))
}

// A caller holding a legacy `host:tmux` key decides a thread by that key without a token, the
// provider read from the key; a thread with no row at all is no execution, a failed probe holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_legacy_key_in_hand_and_a_rowless_thread_decide_without_a_token_pg() {
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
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
    use crate::db::dispatched_sessions::hosted_execution::test_support::{
        TOKEN, owner, record, wire,
    };
    use crate::services::session_host::test_support::InjectedPresenceGuard;
    use crate::services::session_host::thread_launch::{
        HerdrLaunchKind, ThreadLaunch, ThreadLaunchFacts,
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Answer {
        Fresh,
        Bound,
        Tmux,
        Hold,
    }
    use Answer::*;
    use HostPresence::{Missing, Present, ProbeFailed};

    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (herdr_parent, tmux_parent, configured) = (8_118_470, 8_118_480, 8_118_481);
    let _hosts = force_hosts(
        Some("test-node"),
        &[(herdr_parent, "test-node"), (configured, "test-node")],
    );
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
                HerdrLaunchKind::Bound => Bound,
            }
        }
    };
    let cases = [
        ("NewThread", false, None, None, Missing, Fresh),
        ("FreshAfterKill", true, None, None, Missing, Fresh),
        (
            "ResumeTmux",
            true,
            Some("tmux-selector"),
            None,
            Missing,
            Tmux,
        ),
        ("LiveTmuxNoSel", true, None, None, Present, Tmux),
        ("TmuxParentThread", false, None, None, Missing, Tmux),
        (
            "RetiredNative",
            true,
            Some("herdr-native-id"),
            Some(HostedState::Retired),
            Missing,
            Fresh,
        ),
        (
            "RetiredMismatch",
            true,
            Some("herdr-native-id"),
            Some(HostedState::Retired),
            Missing,
            Hold,
        ),
        #[cfg(unix)]
        (
            "RetiredReturned",
            true,
            Some("tmux-selector"),
            Some(HostedState::Retired),
            Missing,
            Tmux,
        ),
        ("OwnBoot", true, Some("tmux-selector"), None, Missing, Fresh),
        ("ProbeFailed", true, None, None, ProbeFailed, Hold),
        #[cfg(unix)]
        (
            "Bound",
            true,
            Some("herdr-native-id"),
            Some(HostedState::Bound),
            ProbeFailed,
            Bound,
        ),
        ("Unread", false, None, None, Missing, Hold),
    ];
    let provider = ProviderKind::Claude;
    for (i, (entry, has_row, selector, state, presence, want)) in cases.into_iter().enumerate() {
        let (channel, relation) = match entry {
            "OwnBoot" => (configured, Relation::NotChild),
            "TmuxParentThread" => (
                8_118_490 + i as u64,
                Relation::Child {
                    parent: tmux_parent,
                },
            ),
            _ => (
                8_118_490 + i as u64,
                Relation::Child {
                    parent: herdr_parent,
                },
            ),
        };
        let _relation = force_relation_for_test(channel, relation);
        let name = format!("AgentDesk-claude-thread-launch-t{channel}");
        let key = format!("claude/{TOKEN}/test-node:{name}");
        let _presence = InjectedPresenceGuard::set(HostSessionRef::tmux(&name), presence);
        let hosted = state.map(|state| {
            let mut owner = owner(&channel.to_string());
            owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
            owner.logical_key = name.clone();
            let mut hosted = record(&owner, "launch-nonce", state);
            let location = hosted.location.as_mut().unwrap();
            location.endpoint_config_key.clone_from(&endpoint.key);
            location.socket_addr = endpoint.socket_path.display().to_string();
            if entry == "RetiredMismatch" {
                location.endpoint_config_key = "other-endpoint".into();
            }
            wire(&hosted)
        });
        if has_row {
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id, hosted_execution, claude_session_id)
                 VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4, $5)",
            )
            .bind(&key)
            .bind(TOKEN)
            .bind(channel.to_string())
            .bind(hosted)
            .bind(selector)
            .execute(&pool)
            .await
            .unwrap();
        }
        #[cfg(unix)]
        if entry == "RetiredReturned" {
            crate::services::tmux_common::host_marker::record_tmux_host_marker(&name);
            assert!(turn_host::returned(&name, "launch-nonce"));
        }
        if entry == "Unread" {
            pool.close().await;
        }
        let row = turn_host::read_row(Some(&pool), Some(&key)).await;
        let facts = ThreadLaunchFacts::from_observation(channel, &key, &row);
        let assert_matches_base = async || {
            let actual = match facts.judge(&provider) {
                ThreadLaunch::Herdr { endpoint, .. } => HostDecision::herdr(endpoint),
                ThreadLaunch::Tmux => HostDecision::Tmux,
                ThreadLaunch::Hold(reason) => HostDecision::Hold(reason),
            };
            let base = host_decision_for_key(Some(&pool), &key, Some(&provider), channel).await;
            assert_eq!(actual, base, "{entry} with flag off");
        };
        // This comparison also covers Bound before the endpoint has a registered host.
        assert_matches_base().await;
        #[cfg(unix)]
        let rig = (want == Bound)
            .then(crate::services::session_host::herdr_socket_rig_tests::HerdrRig::start);
        #[cfg(unix)]
        let _registry = rig.as_ref().map(|rig| {
            assert_eq!(
                classify(facts.judge_with_fresh_policy(&provider, true)),
                Hold
            );
            rig.show_panes(&["pane-1"]);
            rig.registry_as_on_this_thread(
                &endpoint.execution_node,
                &endpoint.key,
                &endpoint.socket_path,
                &endpoint.herdr_session,
            )
        });
        assert_eq!(
            classify(facts.judge_with_fresh_policy(&provider, true)),
            want,
            "{entry}"
        );
        assert_eq!(
            thread_host::next_is_herdr(channel),
            entry == "OwnBoot",
            "{entry} without a cached judgement"
        );

        if entry == "NewThread" {
            assert_eq!(
                classify(facts.judge_with_fresh_policy(&ProviderKind::Codex, true)),
                Tmux
            );
        }
        #[cfg(unix)]
        if let Some(rig) = rig.as_ref() {
            rig.show_panes(&[]);
            assert_matches_base().await;
            assert_eq!(
                classify(facts.judge_with_fresh_policy(&provider, true)),
                Hold,
                "Bound without its pane"
            );
        }
        if entry == "Unread" {
            let facts = ThreadLaunchFacts::from_observation(configured, &key, &row);
            assert_eq!(
                classify(facts.judge(&provider)),
                Fresh,
                "own boot with unread row"
            );
            assert_eq!(
                host_decision_for_key(Some(&pool), &key, Some(&provider), configured).await,
                HostDecision::herdr(endpoint.clone()),
            );
        }
    }
    db.drop().await;
}
