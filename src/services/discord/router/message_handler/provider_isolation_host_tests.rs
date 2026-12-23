//! Worktree reuse against the rows stored under the channel's own key.

use super::*;
use crate::services::discord::host_defer_gate::tests::postgres;
use crate::services::discord::host_key_derivation::test_support::seed_row;
use crate::services::discord::host_teardown_fixture_test_host::shared_on;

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
