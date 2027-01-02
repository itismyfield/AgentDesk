use super::*;
use crate::db::agents::{channel_ai, finish_switch};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::provider::ProviderKind::{Claude, Codex};
use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
use crate::services::git::GitCommand;
use std::path::Path;

fn repository(root: &Path) -> anyhow::Result<(String, crate::config_live_reload::TestLiveGuard)> {
    let repo = root.join("project");
    std::fs::create_dir(&repo)?;
    let repo = repo.to_str().unwrap();
    for args in [
        "init -b main",
        "config user.name Test",
        "config user.email test@example.invalid",
        "remote add origin .",
        "commit --allow-empty -m base",
        "fetch origin",
        "remote set-head origin main",
    ] {
        GitCommand::new()
            .repo(repo)
            .args(args.split_whitespace())
            .run_text()
            .unwrap();
    }
    let guard = crate::config_live_reload::enable_channel_ai_switch_for_test();
    let mut config = (*crate::config_live_reload::current().unwrap()).clone();
    config.agents = serde_json::from_value(
        serde_json::json!([{"id":"thread","name":"Thread","provider":"claude",
            "channels":{"claude":{"id":"1255100","workspace":repo}}}]),
    )?;
    crate::config_live_reload::install(config);
    Ok((repo.to_owned(), guard))
}

async fn start(
    pool: &sqlx::PgPool,
    id: u64,
    provider: &ProviderKind,
    current: &str,
) -> anyhow::Result<Selection> {
    let channel = ChannelId::new(id);
    let parent = (ChannelId::new(1255100), Some("parent".into()));
    let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    let name = session_runtime::synthetic_thread_channel_name("parent", channel);
    {
        let mut data = shared.core.lock().await;
        let session = data.session_entry(channel);
        session.channel_name = Some(name);
        session.current_path = Some(current.to_owned());
    }
    let context = (Some(pool), provider, shared.token_hash.as_str());
    let thread = Selection::thread(context, channel, Some(&parent)).await?;
    let http = Arc::new(poise::serenity_prelude::Http::new("fixture"));
    let io = crate::services::chat::outbound::channel::turn_io(&http);
    let state = (None, false, current.to_owned());
    Ok(Selection::settle(
        (&io, &shared, provider),
        (channel, Some(&parent)),
        thread,
        state,
        "test",
        None,
    )
    .await)
}

async fn switch(
    pool: &sqlx::PgPool,
    id: u64,
    from: &ProviderKind,
    to: &ProviderKind,
    tree: &str,
    node: &str,
    status: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO sessions (session_key,provider,channel_id,cwd,instance_id,status)
            VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(format!("source-{id}"))
    .bind(from.as_str())
    .bind(id.to_string())
    .bind(tree)
    .bind(node)
    .bind(status)
    .execute(pool)
    .await?;
    channel_ai(pool, id, 1255100, from, None).await?;
    channel_ai(pool, id, 1255100, from, Some(to)).await?;
    finish_switch(pool, id, from, to).await?;
    Ok(())
}

#[tokio::test]
async fn thread_worktree_switch_keeps_uncommitted_files_pg() -> anyhow::Result<()> {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (repo, _switch) = repository(root.path())?;
    let node = crate::services::platform::resolve_self_instance_id_without_config();
    for (id, from, to) in [(1255101, Claude, Codex), (1255102, Codex, Claude)] {
        let (tree, _) = create_git_worktree(&repo, &id.to_string(), from.as_str()).unwrap();
        std::fs::write(Path::new(&tree).join("draft.rs"), "uncommitted")?;
        switch(&pool, id, &from, &to, &tree, &node, "idle").await?;
        let (stale, _) = create_git_worktree(&repo, &id.to_string(), to.as_str()).unwrap();
        let session = start(&pool, id, &to, &stale).await?;
        assert_eq!(session.path, tree);
        assert_eq!(
            std::fs::read_to_string(Path::new(&session.path).join("draft.rs"))?,
            "uncommitted"
        );
        assert_eq!(start(&pool, id, &to, &repo).await?.path, tree);
        sqlx::query(
            "INSERT INTO sessions (session_key,provider,channel_id,cwd,instance_id,status)
            VALUES ($1,$2,$3,$4,$5,'idle')",
        )
        .bind(format!("stale-{id}"))
        .bind(to.as_str())
        .bind(id.to_string())
        .bind(&stale)
        .bind(&node)
        .execute(&pool)
        .await?;
        channel_ai(&pool, id, 1255100, &to, Some(&from)).await?;
        finish_switch(&pool, id, &to, &from).await?;
        assert_eq!(start(&pool, id, &from, &stale).await?.path, tree);
    }
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn thread_worktree_fallback_notifies_once_pg() -> anyhow::Result<()> {
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (repo, _switch) = repository(root.path())?;
    let local = crate::services::platform::resolve_self_instance_id_without_config();
    for (id, node, status) in [
        (1255103, "elsewhere", "idle"),
        (1255104, &local, "idle"),
        (1255105, &local, "awaiting_bg"),
    ] {
        let mock = MockDiscord::channel(id).await;
        let _rest = crate::services::chat::state::test_rest::install(mock.http.clone());
        let previous = if id == 1255104 {
            root.path().join("missing").display().to_string()
        } else {
            create_git_worktree(&repo, &id.to_string(), "claude")
                .unwrap()
                .0
        };
        switch(&pool, id, &Claude, &Codex, &previous, node, status).await?;
        let path = start(&pool, id, &Codex, &previous).await?.path;
        assert_ne!(path, previous);
        assert!(session_runtime::db_cwd_is_reusable_worktree(
            Some(&repo),
            Some(&path)
        ));
        assert_eq!(start(&pool, id, &Codex, &repo).await?.path, path);
        let writes = mock.requests_for(id);
        assert_eq!(
            writes
                .iter()
                .filter(|r| r.contains("새 작업 폴더에서 시작합니다."))
                .count(),
            1,
            "{writes:?}"
        );
    }
    let plain = root.path().join("plain").display().to_string();
    std::fs::create_dir(&plain)?;
    let mut config = (*crate::config_live_reload::current().unwrap()).clone();
    config.agents = serde_json::from_value(
        serde_json::json!([{"id":"thread","name":"Thread","provider":"claude",
            "channels":{"claude":{"id":"1255100","workspace":plain}}}]),
    )?;
    crate::config_live_reload::install(config);
    let mock = MockDiscord::channel(1255107).await;
    let _rest = crate::services::chat::state::test_rest::install(mock.http.clone());
    switch(&pool, 1255107, &Claude, &Codex, &plain, &local, "idle").await?;
    for _ in 0..2 {
        assert_eq!(start(&pool, 1255107, &Codex, &plain).await?.path, plain);
    }
    assert!(
        !(mock.requests_for(1255107).iter()).any(|r| r.contains("새 작업 폴더에서 시작합니다."))
    );
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn thread_worktree_survives_source_retirement_pg() -> anyhow::Result<()> {
    use adk_engine::services::maintenance::jobs::worktree_orphan_sweep::{
        fetch_resumable_cwds, sweep_with_owners,
    };
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (repo, _switch) = repository(root.path())?;
    let node = crate::services::platform::resolve_self_instance_id_without_config();
    let id = 1255106;
    let (tree, _) = create_git_worktree(&repo, &id.to_string(), "claude").unwrap();
    switch(&pool, id, &Claude, &Codex, &tree, &node, "idle").await?;
    sqlx::query("UPDATE sessions SET closed_at=now(), claude_session_id=NULL WHERE session_key=$1")
        .bind(format!("source-{id}"))
        .execute(&pool)
        .await?;
    let kept = fetch_resumable_cwds(&pool).await?;
    assert!(kept.contains(&tree));
    let dir = Path::new(&tree);
    let report = sweep_with_owners(
        dir.parent().unwrap(),
        Default::default(),
        &kept,
        Some(Default::default()),
    )
    .await?;
    assert_eq!(report.scanned_dirs, 1);
    assert_eq!(report.orphan_count, 0);
    assert!(dir.is_dir());
    assert_eq!(start(&pool, id, &Codex, &repo).await?.path, tree);
    pool.close().await;
    db.drop().await;
    Ok(())
}
