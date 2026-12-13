use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN;
use crate::services::discord::inflight::seed_session_row_keyed;

const CHANNEL: u64 = 1_479_671_301_387_059_700;

fn key(name: &str) -> String {
    format!("claude/{TOKEN}/mac-mini:{name}")
}

async fn verdict(pool: Option<&PgPool>, key: Option<&str>, tmux: Option<&str>) -> String {
    use crate::services::provider_teardown::TeardownVerdict;
    let host =
        crate::services::turn_host::for_turn(pool, &ProviderKind::Claude, CHANNEL, key).await;
    match for_turn(pool, &ProviderKind::Claude, CHANNEL, key, tmux, &host)
        .await
        .as_ref()
        .map(TeardownClearance::verdict)
    {
        None => "no tmux".to_string(),
        Some(TeardownVerdict::Cleared(session)) => format!("cleared {}", session.name()),
        Some(TeardownVerdict::Refused(_)) => "refused".to_string(),
        Some(TeardownVerdict::Unkeyed) => "unkeyed".to_string(),
        Some(TeardownVerdict::Returned) => "returned".to_string(),
    }
}

// A channel's first turn has no sessions row until its writer posts one, so the verdict
// must follow that post: before it the turn is refused, after it the row admits it.
#[tokio::test]
async fn a_turn_is_cleared_only_by_the_row_its_writer_posted_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (name, first) = ("w2a-first-turn", key("w2a-first-turn"));
    let judged = |key| verdict(Some(&pool), key, Some(name));
    assert_eq!(
        judged(Some(&first)).await,
        "refused",
        "Missing is no legacy answer"
    );
    seed_session_row_keyed(&pool, &first, CHANNEL, None).await;
    assert_eq!(judged(Some(&first)).await, format!("cleared {name}"));
    assert_eq!(
        judged(None).await,
        "unkeyed",
        "only a turn with no key stays name-only"
    );
    let no_tmux = verdict(Some(&pool), Some(&first), None).await;
    assert_eq!(no_tmux, "no tmux");
    let no_pool = verdict(None, Some(&first), Some(name)).await;
    assert_eq!(
        no_pool, "refused",
        "a keyed turn without a pool is not unkeyed"
    );
    pool.close().await;
    db.drop().await;
}

// A scheduled-snapshot turn owns a separate row on the channel; its own exact key admits
// it, where also reading the channel's canonical row would make two rows disagree.
#[tokio::test]
async fn a_snapshot_turn_is_judged_by_its_own_row_only_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (channel_name, snapshot_name) = ("w2a-channel", "w2a-snapshot");
    seed_session_row_keyed(&pool, &key(channel_name), CHANNEL, None).await;
    let (snapshot, channel) = (key(snapshot_name), CHANNEL.to_string());
    let params = HookSessionUpsert {
        session_key: &snapshot,
        instance_id: Some("test-node"),
        agent_id: None,
        provider: "claude",
        status: "idle",
        session_info: None,
        model: None,
        tokens: None,
        cwd: None,
        active_dispatch_id: None,
        thread_channel_id: None,
        channel_id: Some(&channel),
        claude_session_id: None,
        raw_provider_session_id: None,
        turn_start_nonce: None,
        dispatched_origin: false,
    };
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::ScheduledSnapshot,
        discord_token_hash: TOKEN,
        channel_id: &channel,
    };
    let upsert = upsert_hook_session_with_identity_pg(&pool, params, Some(identity));
    upsert.await.unwrap();
    for name in [snapshot_name, channel_name] {
        let judged = verdict(Some(&pool), Some(&key(name)), Some(name)).await;
        assert_eq!(judged, format!("cleared {name}"));
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[test]
fn tmux_launch_creates_no_session_for_herdr_or_hold_judgements_pg() {
    use crate::config::TestEnvVarGuard;
    use crate::config::session_hosts::{force_for_test, herdr_endpoint};
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome::Written,
        HostedLookup, HostedLookupKey, HostedState, bind_pg, install_pending_pg,
        load_hosted_execution_pg, record_launch_evidence_pg,
        test_support::{expected, location, owner, pending},
    };
    use crate::services::provider::CancelToken;
    use crate::services::provider_teardown::test_support::FakeTmux;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    const NOT_ADMITTED: &str = "herdr launch is not admitted";
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let (root, _env) =
        crate::services::tui_prompt_dedupe::binding_context::fixture_after_shared_test_env_lock();
    let fake = FakeTmux::install("s2g");
    fake.mark_missing();
    let claude = root.path().join("claude");
    std::fs::write(&claude, "#!/bin/sh\necho '2.1.0 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _claude =
        TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &claude);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (herdr_parent, tmux_parent) = (8_118_701, 8_118_702);
        let _hosts = force_for_test(Some("test-node"), &[(herdr_parent, "test-node")]);
        let endpoint = herdr_endpoint(herdr_parent).unwrap();
        let child_of = |parent| Relation::Child { parent };
        let _rels = [
            force_relation_for_test(8_118_711, child_of(herdr_parent)),
            force_relation_for_test(8_118_712, child_of(herdr_parent)),
            force_relation_for_test(8_118_713, Relation::Unresolved),
            force_relation_for_test(8_118_714, child_of(tmux_parent)),
            force_relation_for_test(8_118_715, child_of(herdr_parent)),
        ];
        let load =
            async |k: &str| match load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(k))
                .await
            {
                HostedLookup::Found(o) => o,
                other => panic!("unexpected lookup for {k}: {other:?}"),
            };
        let rows = [
            ("herdr_root", herdr_parent, None, false),
            (
                "bound_child",
                8_118_711,
                Some(Some(HostedState::Bound)),
                false,
            ),
            (
                "pending_child",
                8_118_712,
                Some(Some(HostedState::Pending)),
                false,
            ),
            ("unresolved_child", 8_118_713, None, true),
            ("tmux_child", 8_118_714, Some(None), true),
            ("legacy_herdr_child", 8_118_715, Some(None), true),
        ];
        for (label, channel, seed, _) in &rows {
            let Some(state) = seed else { continue };
            let tmux = format!("AgentDesk-claude-s2g-{label}");
            let session_key = format!("claude/{TOKEN}/test-node:{tmux}");
            seed_session_row_keyed(&pool, &session_key, *channel, None).await;
            let Some(state) = state else { continue };
            let mut row_owner = owner(&channel.to_string());
            row_owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
            row_owner.logical_key = tmux;
            let nonce = format!("s2g-nonce-{channel}");
            let pending_row = pending(&row_owner, &nonce);
            assert_eq!(
                install_pending_pg(&pool, &load(&session_key).await, pending_row).await,
                Ok(Written)
            );
            if *state == HostedState::Bound {
                let mut loc = location("pane-s2g");
                loc.endpoint_config_key.clone_from(&endpoint.key);
                loc.socket_addr = endpoint.socket_path.display().to_string();
                let obs = load(&session_key).await;
                let ev = record_launch_evidence_pg(
                    &pool,
                    &obs,
                    &row_owner,
                    &nonce,
                    loc,
                    expected(&nonce, 100),
                );
                assert_eq!(ev.await, Ok(Written));
                assert_eq!(
                    bind_pg(&pool, &load(&session_key).await, &row_owner, &nonce).await,
                    Ok(Written)
                );
            }
        }

        let cwd = root.path().to_str().unwrap();
        for (label, channel, _, admitted) in &rows {
            for provider in [ProviderKind::Claude, ProviderKind::Codex] {
                let direct = crate::services::herdr_launch::TmuxCreatePermit::require(
                    None,
                    Some(*channel),
                    provider,
                );
                assert_eq!(direct.is_ok(), *label == "tmux_child", "direct {label}");
            }
            let tmux = format!("AgentDesk-claude-s2g-{label}");
            let session_key = format!("claude/{TOKEN}/test-node:{tmux}");
            let provider = ProviderKind::Claude;
            let host = crate::services::turn_host::for_turn(
                Some(&pool),
                &provider,
                *channel,
                Some(&session_key),
            )
            .await;
            assert_eq!(
                matches!(host, TurnHost::Tmux),
                *admitted,
                "claude {label}: {host:?}"
            );
            let clearance = for_turn(
                Some(&pool),
                &provider,
                *channel,
                Some(&session_key),
                Some(&tmux),
                &host,
            )
            .await
            .expect(label);
            let _ = fake.take_calls();
            let err = crate::services::claude::tmux_tui_turn_for_tests(
                cwd,
                None,
                Arc::new(CancelToken::new()),
                &tmux,
                &clearance,
                *channel,
            )
            .expect_err(label);
            let created = fake
                .take_calls()
                .iter()
                .any(|c| c.starts_with("new-session"));
            assert_eq!(err == NOT_ADMITTED, !*admitted, "claude {label}: {err}");
            assert_eq!(created, *admitted, "claude {label}: {err}");
        }

        fake.enable_fixture_launch();
        crate::services::platform::tmux::invalidate_availability_cache();
        struct ResetTmuxCache;
        impl Drop for ResetTmuxCache {
            fn drop(&mut self) {
                crate::services::platform::tmux::invalidate_availability_cache();
            }
        }
        let _reset = ResetTmuxCache;
        for (label, channel, _, admitted) in &rows {
            let tmux = format!("AgentDesk-claude-s2g-{label}");
            let session_key = format!("claude/{TOKEN}/test-node:{tmux}");
            let provider = ProviderKind::Codex;
            let host = crate::services::turn_host::for_turn(
                Some(&pool),
                &provider,
                *channel,
                Some(&session_key),
            )
            .await;
            assert_eq!(
                matches!(host, TurnHost::Tmux),
                *admitted,
                "codex {label}: {host:?}"
            );
            let clearance = for_turn(
                Some(&pool),
                &provider,
                *channel,
                Some(&session_key),
                Some(&tmux),
                &host,
            )
            .await
            .expect(label);
            let _ = fake.take_calls();
            let (tx, _rx) = std::sync::mpsc::channel();
            let err = crate::services::codex::execute_command_streaming(
                "hello",
                None,
                cwd,
                tx,
                None,
                None,
                None,
                None,
                Some(&tmux),
                Some(&clearance),
                Some(*channel),
                Some(ProviderKind::Codex),
                None,
                None,
                None,
                None,
                false,
            )
            .expect_err(label);
            let created = fake
                .take_calls()
                .iter()
                .any(|c| c.starts_with("new-session"));
            assert_eq!(err == NOT_ADMITTED, !*admitted, "codex {label}: {err}");
            if !*admitted {
                assert!(!created, "codex {label} must create 0 tmux sessions");
            }
        }
        pool.close().await;
        db.drop().await;
    });
}
