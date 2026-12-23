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
fn restart_with_a_competing_repo_keeps_only_its_own_worktree_and_conversation_pg() {
    use crate::services::discord::adk_session::build_namespaced_session_key;
    let root = crate::config::TestRuntimeRootGuard::new();
    let config = root.path().join("bindings.yaml");
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &config,
    );
    let providers = [
        ProviderKind::Antigravity,
        ProviderKind::Claude,
        ProviderKind::Codex,
    ];
    let channel = |n: usize| ChannelId::new(1_250_000_000_000_000_001 + n as u64);
    let bindings: Vec<_> = providers.iter().enumerate().map(|(i,p)| {
        let provider = p.as_str();
        serde_json::json!({"id": format!("agent-{i}"), "name": format!("agent-{i}"), "provider":provider,
            "channels":{(provider):{"id":channel(i).to_string(),"name":format!("owner-{i}"),"isolate_override":true}}})
    }).collect();
    std::fs::write(
        config,
        serde_json::json!({"server":{}, "agents":bindings}).to_string(),
    )
    .unwrap();
    let parent = root.path().canonicalize().unwrap().join("base");
    std::fs::create_dir(&parent).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&parent)
            .args([
                "-c",
                "user.name=Agent",
                "-c",
                "user.email=agent@example.test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["commit", "--allow-empty", "-qm", "fixture"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    crate::services::tui_prompt_dedupe::run_serial_test(async {
        let (db, pool) = postgres().await;
        let shared = shared_on(&pool).await;
        let base = parent.to_str().unwrap();
        let peer = channel(9);
        shared.core.lock().await.session_entry(peer).current_path = Some(base.to_string());
        for (i, p) in providers.iter().enumerate() {
            let cid = channel(i);
            let name = format!("owner-{i}");
            let key = build_namespaced_session_key(
                &shared.token_hash,
                p,
                &p.build_tmux_session_name(&name),
            );
            let dir = root.path().join("worktrees").join(&name);
            std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
            let own = dir.to_str().unwrap();
            git(&["worktree", "add", "-qb", &name, own, "HEAD"]);
            seed_row(
                &pool,
                p.as_str(),
                Some(&shared.token_hash),
                &key,
                cid.get(),
                None,
            )
            .await;
            sqlx::query("UPDATE sessions SET cwd=$2 WHERE session_key=$1")
                .bind(&key)
                .bind(own)
                .execute(&pool)
                .await
                .unwrap();
            let sid = format!("conversation-{i}");
            {
                let mut core = shared.core.lock().await;
                let session = core.session_entry(cid);
                session.current_path = Some(base.to_string());
                session.channel_name = Some(name.clone());
                session.session_id = Some(sid.clone());
            }
            let mut cwd = base.to_string();
            let outcome =
                ensure_provider_worktree_isolation(&shared, cid, &mut cwd, p, Some(&name)).await;
            assert!(
                !outcome.applied && outcome.stale_session_id.is_none(),
                "{p:?}"
            );
            assert_eq!(cwd, own);
            let core = shared.core.lock().await;
            let session = &core.sessions[&cid];
            assert_eq!(session.current_path.as_deref(), Some(own));
            assert_eq!(session.worktree.as_ref().unwrap().worktree_path, own);
            assert_eq!(session.session_id.as_deref(), Some(sid.as_str()));
        }
        let owner = channel(0);
        let name = "owner-0";
        let owned = root.path().join("worktrees").join(name);
        {
            let mut core = shared.core.lock().await;
            let target = core.session_entry(owner);
            target.worktree = None;
            target.current_path = Some(base.to_string());
            let occupied = core.session_entry(peer);
            occupied.current_path = Some(owned.display().to_string());
            occupied.worktree = Some(crate::services::discord::session_runtime::WorktreeInfo {
                original_path: base.to_string(),
                worktree_path: owned.display().to_string(),
                branch_name: name.to_string(),
            });
        }
        let mut changed = base.to_string();
        let denied = ensure_provider_worktree_isolation(
            &shared,
            owner,
            &mut changed,
            &ProviderKind::Antigravity,
            Some(name),
        )
        .await;
        assert!(denied.applied);
        assert_ne!(changed, owned.to_str().unwrap());
        pool.close().await;
        db.drop().await;
    });
}
