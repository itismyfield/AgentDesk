//! A model change saved on a local Claude TUI, kept across a restart and applied at the next turn
//! by restarting the TUI on its own session.

use super::*;

pub(super) const TOKEN: &str = "test-token";

impl Fixture {
    /// Names `node`, else this node, as the owner on the channel's sessions row, as a save checks;
    /// returns the owner it named before.
    pub(super) async fn own(&self, node: Option<String>) -> String {
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config;
        let pool = self.shared.pg_pool.as_ref().unwrap();
        let channel = self.channel.get().to_string();
        let before = sqlx::query_scalar("SELECT instance_id FROM sessions WHERE channel_id = $1")
            .bind(&channel)
            .fetch_one(pool)
            .await
            .unwrap();
        sqlx::query("UPDATE sessions SET instance_id = $2 WHERE channel_id = $1")
            .bind(&channel)
            .bind(node.unwrap_or_else(local))
            .execute(pool)
            .await
            .unwrap();
        before
    }

    pub(super) async fn relaunch_pending(&self) -> bool {
        let key = self.channel.get().to_string();
        let settings = self.shared.settings.read().await;
        settings.channel_relaunch_pending.contains(&key)
    }

    pub(super) fn stored_relaunch_pending(&self) -> bool {
        let stored = crate::services::discord::settings::load_bot_settings(TOKEN);
        let key = self.channel.get().to_string();
        stored.channel_relaunch_pending.contains(&key)
    }

    /// A restart: memory starts empty, the boot audit rewrites the settings file, and the settings
    /// and model overrides are read back from disk as boot restores them.
    pub(super) async fn restart(&self) {
        self.shared
            .settings
            .write()
            .await
            .channel_relaunch_pending
            .clear();
        let models = &self.shared.overrides.model_overrides;
        models.clear();
        let root = crate::config::runtime_root().unwrap();
        let audit = crate::services::discord_config_audit::audit_and_reconcile_config_only;
        let loaded = crate::services::discord_config_audit::load_runtime_config(&root).unwrap();
        audit(&root, loaded.config, loaded.path, loaded.existed, false).unwrap();
        let stored = crate::services::discord::settings::load_bot_settings(TOKEN);
        let boot = crate::services::discord::runtime_bootstrap::restored_model_overrides;
        let restore = crate::services::discord::runtime_bootstrap::restore_model_overrides;
        restore(models, &boot(&stored));
        *self.shared.settings.write().await = stored;
    }

}

// A new save gives every TUI sharing the setting its retry again, though the saved value is the one
// whose kill already failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_save_restores_the_retry_of_each_tui_sharing_it_pg() {
    let test = "services::discord::commands::control::relaunch_tests::model_tests::a_new_save_restores_the_retry_of_each_tui_sharing_it_pg";
    if !api_child(test) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fx = Fixture::new(12, RuntimeHandoffKind::ClaudeTui).await;
    let _idle = crate::services::discord::router::set_hosted_tui_promote_busy_for_tests(false);
    const THREAD: &str = "64860000-0000-4000-8000-000000000013";
    let (thread, thread_name) = sharing_thread(&fx, 13, THREAD, Some(false)).await;
    fx.tmux.fail_kills();
    assert!(fx.consume().await.is_none());
    assert!(fx.consume_on(thread).await.is_none());

    let save = super::super::super::config::update_channel_fast_mode;
    let owner = fx.own(None).await;
    for enabled in [false, true] {
        let saved = save(
            &fx.shared,
            TOKEN,
            fx.channel,
            &ProviderKind::Claude,
            enabled,
            fx.channel,
        );
        assert!(saved.await.unwrap());
    }
    fx.own(Some(owner)).await;
    assert!(fx.consume().await.is_none());
    assert!(fx.pending(), "the new save keeps its retry");
    assert!(fx.consume_on(thread).await.is_none());
    let said = fx.said();
    let retries = said
        .iter()
        .filter(|call| call.contains("한 번 더 시도"))
        .count();
    assert_eq!(retries, 4, "{said:?}");
    assert!(
        !said.iter().any(|call| call.contains("2회 실패")),
        "{said:?}"
    );
    super::super::relaunch::forget(fx.channel);
    super::super::relaunch::forget(thread);
    tc::cleanup_session_temp_files(&fx.name);
    tc::cleanup_session_temp_files(&thread_name);
}

/// A transcript holding one answer of `session` by `old`, then, past the returned offset, `new`.
pub(super) fn transcript(dir: &Path, old: &str, new: Option<Value>) -> (PathBuf, u64) {
    let path = dir.join("session.jsonl");
    let answer = |model: &str| {
        serde_json::json!({"type": "assistant", "sessionId": SESSION,
            "message": {"model": model}})
        .to_string()
    };
    let before = format!("{}\n", answer(old));
    let after = new.map_or(String::new(), |record| format!("{record}\n"));
    std::fs::write(&path, format!("{before}{after}")).unwrap();
    (path, before.len() as u64)
}

pub(super) fn model_confirm(transcript: PathBuf, offset: u64) -> Confirm {
    let model = super::super::relaunch_confirm::ModelCheck {
        requested: Some("sonnet".to_string()),
        effort: None,
        transcript: Some(transcript),
        offset,
    };
    Confirm {
        model: Some(model),
        ..confirm(999.0)
    }
}

// The model a change brought up is the first answer written after the old process ended, reported
// beside what was asked; an answer the API failed is not taken for the model.
#[tokio::test]
async fn the_confirmation_reports_the_first_answer_after_the_old_process() {
    let dir = tempfile::tempdir().unwrap();
    let same = || async { Some(SESSION.to_string()) };
    write_record(dir.path(), SESSION, 1_000.0);
    let status = "재기동 확인 — 같은 세션 `64860000` · 표시 모델 `claude-opus-4-7` · effort `high` · fast 설정 전달됨(켬 요청, 표시 꺼짐). 실제 활성은 계정·모델 조건에 따릅니다";
    let new = serde_json::json!({"type": "assistant", "sessionId": SESSION,
        "message": {"model": "claude-sonnet-5-5"}});

    let (path, offset) = transcript(dir.path(), "claude-haiku-5-5", Some(new));
    let notice = confirm_notice(&model_confirm(path, offset), dir.path(), same, &WAITS).await;
    assert_eq!(
        notice,
        format!("{status}\n응답 모델 `claude-sonnet-5-5`(요청 `sonnet`).")
    );

    let failed = serde_json::json!({"type": "assistant", "sessionId": SESSION,
        "isApiErrorMessage": true, "message": {"model": "<synthetic>"}});
    let (path, offset) = transcript(dir.path(), "claude-haiku-5-5", Some(failed));
    let notice = confirm_notice(&model_confirm(path, offset), dir.path(), same, &WAITS).await;
    assert_eq!(
        notice,
        format!("{status}\n모델 적용 미확인(응답 오류, 요청 `sonnet`).")
    );

    let (path, offset) = transcript(dir.path(), "claude-haiku-5-5", None);
    let notice = confirm_notice(&model_confirm(path, offset), dir.path(), same, &WAITS).await;
    assert_eq!(
        notice,
        format!("{status}\n응답 모델 미확인(요청 `sonnet`).")
    );
}

// A move to another session while the answer is awaited ends the wait with the context-loss notice.
#[tokio::test]
async fn a_switch_while_awaiting_the_answer_ends_with_its_notice() {
    let dir = tempfile::tempdir().unwrap();
    write_record(dir.path(), SESSION, 1_000.0);
    let (path, offset) = transcript(dir.path(), "claude-haiku-5-5", None);
    let rounds = std::sync::atomic::AtomicUsize::new(0);
    let current = || {
        let round = rounds.fetch_add(1, Ordering::SeqCst);
        async move {
            let other = "77770000-0000-4000-8000-000000000002";
            Some(if round < 20 { SESSION } else { other }.to_string())
        }
    };

    let notice = confirm_notice(&model_confirm(path, offset), dir.path(), current, &WAITS).await;
    assert_eq!(
        notice,
        "재기동 뒤 다른 세션 `77770000`으로 시작됐습니다(이전 세션 `64860000`의 맥락 소실)."
    );
}
