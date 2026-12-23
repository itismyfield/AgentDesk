//! The runtime-kind recreate against the rows stored under the turn's own key.

use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record, wire};
use crate::services::discord::host_defer_gate::tests::{Case, postgres};
use crate::services::discord::host_key_derivation::test_support::seed_row;
use crate::services::discord::host_teardown_fixture_test_host::shared_on;
use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key};
use crate::services::provider_teardown::test_support::FakeTmux;

fn wrapper_binding() -> crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
    crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
        runtime_kind: RuntimeHandoffKind::LegacyTmuxWrapper,
        output_path: "/runtime/p4c1-wrapper.jsonl".to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: None,
        last_offset: 0,
        relay_last_offset: None,
    }
}

/// Runs the recreate on a live wrapper session and reports whether it was killed and
/// whether its runtime binding survived.
async fn reconcile(
    shared: &SharedData,
    tmux: &FakeTmux,
    channel: u64,
    key: Option<&str>,
    name: &str,
) -> (bool, bool) {
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(name, wrapper_binding());
    reconcile_managed_tmux_runtime_kind_for_config(
        shared,
        &ProviderKind::Claude,
        serenity::ChannelId::new(channel),
        key,
        Some(name),
        Some(RuntimeHandoffKind::ClaudeTui),
    )
    .await;
    let killed = tmux
        .take_calls()
        .iter()
        .any(|c| c.starts_with("kill-session"));
    let bound = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(name);
    (killed, bound.is_some())
}

// A live session of the wrong runtime kind is killed and forgotten only when the turn's
// key reads a legacy row or no row yet; a kept session keeps its pane and binding.
#[test]
fn a_runtime_kind_mismatch_recreates_only_what_the_turn_key_admits_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    crate::services::tui_prompt_dedupe::run_serial_test(async {
        crate::services::tui_prompt_dedupe::reset_state_for_tests();
        let tmux = FakeTmux::install("-");
        let (db, pool) = postgres().await;
        let shared = shared_on(&pool).await;
        let channel_of = |n: u64| 1_479_671_299_918_000_000 + n;
        for (n, case) in Case::ALL.into_iter().enumerate() {
            let name = format!("AgentDesk-claude-p4c1-kind-{n}");
            let key = channel_key(&shared, &name);
            case.seed(&pool, &key, &name, channel_of(n as u64)).await;
            let got = reconcile(&shared, &tmux, channel_of(n as u64), Some(&key), &name).await;
            assert_eq!(got, (case.admitted(), !case.admitted()), "{case:?}");
        }

        // A row written under the channel's old name still decides through its channel row.
        for (n, stored) in [(80, Stored::Legacy), (81, Stored::Hosted)] {
            let old = format!("AgentDesk-claude-p4c1-kind-old-{n}");
            let mut row_owner = owner(&channel_of(n).to_string());
            row_owner.discord_token_hash = shared.token_hash.clone();
            let raw = (stored == Stored::Hosted)
                .then(|| wire(&record(&row_owner, "n1", HostedState::Bound)));
            let hash = Some(shared.token_hash.as_str());
            let old_key = channel_key(&shared, &old);
            seed_row(&pool, "claude", hash, &old_key, channel_of(n), raw).await;
            let name = format!("AgentDesk-claude-p4c1-kind-new-{n}");
            let key = channel_key(&shared, &name);
            let got = reconcile(&shared, &tmux, channel_of(n), Some(&key), &name).await;
            let admitted = stored == Stored::Legacy;
            assert_eq!(got, (admitted, !admitted), "renamed {stored:?}");
        }

        let unkeyed = reconcile(
            &shared,
            &tmux,
            channel_of(90),
            None,
            "AgentDesk-claude-p4c1-nokey",
        );
        assert_eq!(
            unkeyed.await,
            (true, false),
            "a turn with no key keeps main's path"
        );
        pool.close().await;
        let name = "AgentDesk-claude-p4c1-kind-0";
        let key = channel_key(&shared, name);
        let unread = reconcile(&shared, &tmux, channel_of(0), Some(&key), name).await;
        assert_eq!(
            unread,
            (false, true),
            "a failed row read is not a legacy answer"
        );
        db.drop().await;
    });
}

#[test]
fn a_channel_keeps_its_worktree_and_conversation_when_another_holds_the_repo_first_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    crate::services::tui_prompt_dedupe::run_serial_test(async {
        let (db, pool) = postgres().await;
        let shared = shared_on(&pool).await;
        let repo = root.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "-b", "main"][..],
            &["config", "user.email", "isolation@test.invalid"],
            &["config", "user.name", "Isolation"],
            &["commit", "--allow-empty", "-m", "initial"],
        ] {
            let git = crate::services::git::GitCommand::new();
            git.repo(&repo).args(args).run_output().unwrap();
        }
        let repo = repo.canonicalize().unwrap().display().to_string();
        for (n, provider) in [
            ProviderKind::Antigravity,
            ProviderKind::Claude,
            ProviderKind::Codex,
        ]
        .into_iter()
        .enumerate()
        {
            let channel = ChannelId::new(833_901_000 + n as u64);
            let audit = ChannelId::new(833_902_000 + n as u64);
            crate::services::discord::agentdesk_config::write_bindings_for_test(
                root.path(),
                serde_json::json!([{"id": "owner", "name": "Owner", "provider": provider.as_str(),
                    "channels": {(provider.as_str()): {"id": channel.to_string(), "isolate_override": true}}}]),
            );
            let name = format!("own-{n}");
            let (own, _) = create_git_worktree(&repo, &name, provider.as_str()).unwrap();
            for (id, name) in [(audit, "audit"), (channel, name.as_str())] {
                crate::services::discord::rebind_channel_session(&shared, id, &repo, "kept").await;
                let mut data = shared.core.lock().await;
                data.sessions.get_mut(&id).unwrap().channel_name = Some(name.into());
            }
            let key = build_adk_session_key(&shared, channel, &provider, None)
                .await
                .unwrap();
            let hash = Some(shared.token_hash.as_str());
            seed_row(&pool, provider.as_str(), hash, &key, channel.get(), None).await;
            sqlx::query("UPDATE sessions SET cwd = $2 WHERE session_key = $1")
                .bind(&key)
                .bind(&own)
                .execute(&pool)
                .await
                .unwrap();
            let mut path = repo.clone();
            let outcome = ensure_provider_worktree_isolation(
                &shared,
                channel,
                &mut path,
                &provider,
                Some(name.as_str()),
            )
            .await;
            assert!(!outcome.applied, "{provider:?}");
            assert_eq!(path, own, "{provider:?}");
            let data = shared.core.lock().await;
            let session = &data.sessions[&channel];
            assert_eq!(session.session_id.as_deref(), Some("kept"), "{provider:?}");
            assert_eq!(
                session.current_path.as_deref(),
                Some(own.as_str()),
                "{provider:?}"
            );
            drop(data);

            sqlx::query(
                "UPDATE sessions SET channel_id = NULL, identity_kind = NULL,
                     discord_token_hash = NULL WHERE session_key = $1",
            )
            .bind(&key)
            .execute(&pool)
            .await
            .unwrap();
            crate::services::discord::rebind_channel_session(&shared, channel, &repo, "kept").await;
            crate::services::discord::rebind_channel_session(&shared, audit, &own, "other").await;
            let mut path = repo.clone();
            ensure_provider_worktree_isolation(&shared, channel, &mut path, &provider, Some(&name))
                .await;
            assert_ne!(path, own, "{provider:?}");
        }
        pool.close().await;
        db.drop().await;
    });
}
