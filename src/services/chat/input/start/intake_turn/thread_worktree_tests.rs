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

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn thread_folder_kept_across_restart_and_entries_pg() -> anyhow::Result<()> {
    use crate::config::session_hosts::force_config_for_test;
    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::domain::provider::ProviderKind::Antigravity;
    use crate::services::agy_acp::{
        Launch,
        plan::RecordedStdio,
        relay::{Relay, launch::RelayLaunch},
    };
    use crate::services::chat::agy_delivery::record_custody_scan;
    use crate::services::chat::input::boot_probe;
    use crate::services::chat::input::test_fixture::intake_request;
    use crate::services::chat::session_runtime::{
        ReusableFolder, resolve_reusable_folder, select_auto_start_folder,
    };
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    use crate::services::git::{is_managed_worktree_path, restored_worktree_belongs_to_parent};
    use crate::services::session_host::{
        HostKind,
        registry::session_core_rig_tests::{FakeCore, boot_config},
        surface_policy::{Relation, force_relation_for_test},
    };
    use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override, ownership};
    use crate::services::turn_orchestrator::{
        PendingQueueItem, queued_head::v2::source_admission::Admitted, test_support::queue_item,
    };
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use axum::http::Method;
    use serde_json::json;
    use std::sync::atomic::Ordering;

    let init_repo = |dir: &Path| -> anyhow::Result<String> {
        std::fs::create_dir_all(dir)?;
        let path = dir.canonicalize()?.display().to_string();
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
                .repo(&path)
                .args(args.split_whitespace())
                .run_text()
                .unwrap();
        }
        Ok(path)
    };

    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let missing_cli = root.path().join("missing-cli");
    let _no_claude = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_CLAUDE_PATH",
        missing_cli.as_os_str(),
    );
    let _no_codex = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_CODEX_PATH",
        missing_cli.as_os_str(),
    );
    let _no_agy = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_AGY_PATH",
        missing_cli.as_os_str(),
    );
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let repo = init_repo(&root.path().join("repo-a"))?;
    let other_repo = init_repo(&root.path().join("repo-b"))?;
    let core = FakeCore::start(HostKind::HerdrCore);
    let make_config = |workspace: &str| -> anyhow::Result<crate::config::Config> {
        let mut config = boot_config(("test-node", "1255200", &Claude), core.kind(), &[&core]);
        for id in ["1255200", "1255210", "1255220"] {
            config
                .session_hosts
                .herdr_core
                .channels
                .insert(id.into(), "core".into());
        }
        config.session_hosts.herdr_core.default_endpoint = Some("core".into());
        config.agy_acp.enabled = true;
        config.tui_o = Some(serde_json::from_value(
            json!({"writer": {"channels": [1255200u64, 1255210, 1255220]}}),
        )?);
        config.agents = serde_json::from_value(json!([
            {"id":"a-claude","name":"C","provider":"claude",
             "channels":{"claude":{"id":"1255200","runtime":"tui","workspace":workspace}}},
            {"id":"a-codex","name":"X","provider":"codex",
             "channels":{"codex":{"id":"1255210","runtime":"tui","workspace":workspace}}},
            {"id":"a-agy","name":"A","provider":"antigravity",
             "channels":{"antigravity":{"id":"1255220","workspace":workspace}}}
        ]))?;
        Ok(config)
    };
    let config = make_config(&repo)?;
    crate::config_live_reload::install(config.clone());
    let _hosts = force_config_for_test(&config);
    let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
    let prev_enabled = crate::services::agy_acp::ENABLED.swap(true, Ordering::Relaxed);
    for provider in [&Claude, &Codex, &Antigravity] {
        ownership::gate(provider.as_str()).acquired();
    }
    record_custody_scan(root.path(), [1255200, 1255210, 1255220]);

    let discord = MockDiscord::start_with(Arc::new(|method, path| {
        if *method != Method::GET {
            return None;
        }
        let id = path
            .rsplit('/')
            .next()
            .and_then(|segment| segment.parse::<u64>().ok())?;
        let body = match id {
            1255200 | 1255210 | 1255220 => {
                json!({"id": id.to_string(), "type": 0, "name": "parent", "guild_id": "1"})
            }
            1255201..=1255209 => {
                json!({"id": id.to_string(), "type": 11, "parent_id": "1255200", "name": "t", "guild_id": "1"})
            }
            1255211..=1255219 => {
                json!({"id": id.to_string(), "type": 11, "parent_id": "1255210", "name": "t", "guild_id": "1"})
            }
            1255221..=1255229 => {
                json!({"id": id.to_string(), "type": 11, "parent_id": "1255220", "name": "t", "guild_id": "1"})
            }
            _ => return None,
        };
        Some((200, body))
    }))
    .await;
    let io = crate::services::chat::outbound::channel::turn_io(&discord.http);
    let _probe_guard = boot_probe::install_final_local_probe(|_| unreachable!());
    let mut starts = boot_probe::observe_turn_starts();

    let make_shared = |provider: &ProviderKind| {
        let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let inner = Arc::get_mut(&mut shared).unwrap();
        inner.provider = provider.clone();
        inner.restart.reconcile_done.store(true, Ordering::Release);
        shared
    };
    let seed_db_cwd =
        |provider: &ProviderKind, shared: &SharedData, channel: ChannelId, cwd: &str| {
            let pool = pool.clone();
            let token_hash = shared.token_hash.clone();
            let provider = provider.clone();
            let name = if matches!(channel.get(), 1255200 | 1255210 | 1255220) {
                "parent".to_owned()
            } else {
                session_runtime::synthetic_thread_channel_name("parent", channel)
            };
            let key = adk_session::build_namespaced_session_key(
                &token_hash,
                &provider,
                &provider.build_tmux_session_name(&name),
            );
            let cwd = cwd.to_owned();
            async move {
                sqlx::query(
                    "INSERT INTO sessions (session_key, provider, status, cwd, channel_id, \
                 identity_kind, discord_token_hash, last_heartbeat) \
                 VALUES ($1, $2, 'idle', $3, $4, 'discord_channel', $5, NOW()) \
                 ON CONFLICT (session_key) DO UPDATE SET cwd = EXCLUDED.cwd",
                )
                .bind(&key)
                .bind(provider.as_str())
                .bind(&cwd)
                .bind(channel.get().to_string())
                .bind(&token_hash)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
    let admit_and_claim = |shared: Arc<SharedData>, channel: ChannelId, msg: u64| async move {
        let mailbox = shared.mailbox(channel);
        let ctx = shared.queue_persistence_context(&shared.provider);
        mailbox.v2_ensure_channel(&ctx, channel).await.unwrap();
        let item: PendingQueueItem = queue_item(channel.get(), msg, 7, 5, "hello");
        let admitted = mailbox
            .v2_admit_ticket(item, format!("ticket-{channel}-{msg}"))
            .await
            .unwrap();
        assert!(matches!(admitted, Admitted::Queued | Admitted::Duplicate));
        OwnerTurn::claimed_for_test(&shared, channel).await.0
    };
    let run_discord =
        async |provider: &ProviderKind,
               channel: ChannelId,
               msg: u64,
               starts: &mut tokio::sync::mpsc::UnboundedReceiver<(u64, u64, bool)>| {
            let shared = make_shared(provider);
            let io = io.clone();
            shared.settings.write().await.provider = provider.clone();
            let owner = admit_and_claim(shared.clone(), channel, msg).await;
            let deps = IntakeDeps {
                io,
                cache: None,
                ctx_for_chained_dispatch: None,
                shared: &shared,
                token: "test-token",
            };
            let req = intake_request(channel.get(), msg);
            handle_text_message(&deps, req, (None, None, Some(owner)), Vec::new(), false)
                .await
                .unwrap();
            assert_eq!(
                await_within(starts.recv(), WAIT_CAP).await,
                Some((channel.get(), msg, true))
            );
            let core = shared.core.lock().await;
            let session = &core.sessions[&channel];
            (
                session.current_path.clone().unwrap(),
                session.worktree.is_some(),
            )
        };
    let run_headless =
        |provider: &ProviderKind, channel: ChannelId, parent: ChannelId, msg: u64| {
            let shared = make_shared(provider);
            let provider = provider.clone();
            let io = io.clone();
            async move {
                shared.settings.write().await.provider = provider.clone();
                let owner = admit_and_claim(shared.clone(), channel, msg).await;
                let mut owner = Some(owner);
                let ctx = json!({
                    "source": "routine",
                    "request_owner": 7,
                    "is_dm": false,
                    "metadata": {"parent_channel_id": parent.get().to_string()},
                });
                let _ = super::super::headless_turn::start_owner_headless(
                    (&io, &shared, "test-token"),
                    channel,
                    ("scheduled check", &ctx),
                    &mut owner,
                )
                .await;
                let core = shared.core.lock().await;
                let session = &core.sessions[&channel];
                (
                    session.current_path.clone().unwrap(),
                    session.worktree.is_some(),
                )
            }
        };

    for (provider, parent_id, base) in [
        (&Claude, 1255200u64, 1255201u64),
        (&Codex, 1255210u64, 1255211u64),
        (&Antigravity, 1255220u64, 1255221u64),
    ] {
        let parent = ChannelId::new(parent_id);

        let t_sched = ChannelId::new(base);
        let _rel = force_relation_for_test(t_sched.get(), Relation::Child { parent: parent_id });
        let (opened, _) = run_headless(provider, t_sched, parent, base * 10 + 1).await;
        seed_db_cwd(provider, &make_shared(provider), t_sched, &opened).await;
        let (after_restart, _) = run_discord(provider, t_sched, base * 10 + 2, &mut starts).await;
        assert_eq!(
            after_restart, opened,
            "{provider:?} scheduled -> restart -> discord"
        );

        let t_ws = ChannelId::new(base + 1);
        let _rel_ws = force_relation_for_test(t_ws.get(), Relation::Child { parent: parent_id });
        seed_db_cwd(provider, &make_shared(provider), t_ws, &repo).await;
        let (ws_after, ws_has_wt) =
            run_discord(provider, t_ws, (base + 1) * 10 + 1, &mut starts).await;
        assert_eq!(
            ws_after, repo,
            "{provider:?} workspace thread -> restart -> discord"
        );
        assert!(!ws_has_wt, "{provider:?} workspace thread keeps workspace");
        let (ws_headless, ws_h_flag) =
            run_headless(provider, t_ws, parent, (base + 1) * 10 + 2).await;
        assert_eq!(
            (ws_headless, ws_h_flag),
            (repo.clone(), false),
            "{provider:?} workspace thread -> restart -> headless"
        );

        let t_wt = ChannelId::new(base + 2);
        let _rel_wt = force_relation_for_test(t_wt.get(), Relation::Child { parent: parent_id });
        let (managed_wt, _) =
            create_git_worktree(&repo, &format!("wt-{}", t_wt.get()), provider.as_str()).unwrap();
        seed_db_cwd(provider, &make_shared(provider), t_wt, &managed_wt).await;
        let (wt_discord, wt_d_flag) =
            run_discord(provider, t_wt, (base + 2) * 10 + 1, &mut starts).await;
        assert_eq!((wt_discord, wt_d_flag), (managed_wt.clone(), true));
        let (wt_headless, wt_h_flag) =
            run_headless(provider, t_wt, parent, (base + 2) * 10 + 2).await;
        assert_eq!(
            (wt_headless, wt_h_flag),
            (managed_wt, true),
            "{provider:?} worktree -> restart -> headless"
        );
    }

    let t_live_no_db = ChannelId::new(1255204);
    let _rel_live =
        force_relation_for_test(t_live_no_db.get(), Relation::Child { parent: 1255200 });
    let nonce = uuid::Uuid::new_v4();
    let plan = RecordedStdio {
        logical_channel: 1255200,
        core: None,
        owner: HostedOwner {
            provider: Claude.as_str().into(),
            discord_token_hash: make_shared(&Claude).token_hash.clone(),
            channel_id: t_live_no_db.get().to_string(),
            logical_key: "adk-1255204".into(),
            owner_node: "test-node".into(),
            runtime_root: root.path().display().to_string(),
        },
        identity: SessionIdentityKind::DiscordChannel,
        execution_nonce: nonce,
    };
    let launch_cfg = Launch {
        program: "/bin/true".into(),
        resolution: None,
        args: Vec::new(),
        cwd: repo.clone().into(),
        env: Vec::new(),
        unset_env: Vec::new(),
    };
    let relay_launch = RelayLaunch::prepare(
        &root.path().join("ar"),
        plan,
        &launch_cfg,
        "core".into(),
        Path::new("/bin/true"),
    )?;
    let _relay = Relay::create(relay_launch.dir(), relay_launch.header().clone())?;
    let lock_file = std::fs::File::open(relay_launch.dir().parent().unwrap())?;
    lock_file.lock_shared()?;
    let no_db_reused = resolve_reusable_folder(
        (None, &make_shared(&Claude).token_hash, &Claude),
        ("parent-t-1255204", t_live_no_db.get(), 1255200),
        (&repo, true),
        None,
        None,
    )
    .await;
    assert_eq!(no_db_reused, Some(ReusableFolder::Workspace(repo.clone())));
    let no_db_shared = make_shared_data_for_tests_with_storage(None);
    let (no_db_wt, no_db_isolated) = select_auto_start_folder(
        (None, &no_db_shared.token_hash, &Claude),
        &no_db_shared.core,
        (t_live_no_db, 1255200, true),
        (Some("parent-t-1255204"), &repo, None, false),
        None,
        None,
    )
    .await;
    assert!(no_db_wt.is_none() && !no_db_isolated);
    let (live_path, live_wt) = run_discord(&Claude, t_live_no_db, 12552041, &mut starts).await;
    assert_eq!(
        live_path, repo,
        "db unreadable or missing falls back to live relay cwd"
    );
    assert!(!live_wt);
    drop(lock_file);

    let t_deleted = ChannelId::new(1255205);
    let _rel_del = force_relation_for_test(t_deleted.get(), Relation::Child { parent: 1255200 });
    let (gone_wt, _) = create_git_worktree(&repo, "deleted-wt", "claude").unwrap();
    seed_db_cwd(&Claude, &make_shared(&Claude), t_deleted, &gone_wt).await;
    std::fs::remove_dir_all(&gone_wt)?;
    let (recreated, recreated_wt) = run_discord(&Claude, t_deleted, 12552051, &mut starts).await;
    assert_ne!(recreated, gone_wt);
    assert!(recreated_wt && is_managed_worktree_path(&recreated));
    assert!(restored_worktree_belongs_to_parent(&repo, &recreated));

    let t_fresh = ChannelId::new(1255206);
    let _rel_fresh = force_relation_for_test(t_fresh.get(), Relation::Child { parent: 1255200 });
    let (fresh_path, fresh_wt) = run_discord(&Claude, t_fresh, 12552061, &mut starts).await;
    assert_ne!(fresh_path, repo);
    assert!(fresh_wt && is_managed_worktree_path(&fresh_path));
    assert!(restored_worktree_belongs_to_parent(&repo, &fresh_path));

    let main_ch = ChannelId::new(1255200);
    seed_db_cwd(&Claude, &make_shared(&Claude), main_ch, &repo).await;
    let (main_path, main_wt) = run_discord(&Claude, main_ch, 12552001, &mut starts).await;
    assert_eq!(main_path, repo);
    assert!(!main_wt);

    let t_switched = ChannelId::new(1255207);
    let _rel_sw = force_relation_for_test(t_switched.get(), Relation::Child { parent: 1255200 });
    let (old_wt, _) = create_git_worktree(&repo, "old-ws-wt", "claude").unwrap();
    seed_db_cwd(&Claude, &make_shared(&Claude), t_switched, &old_wt).await;
    crate::config_live_reload::install(make_config(&other_repo)?);
    let (switched_path, switched_wt) =
        run_discord(&Claude, t_switched, 12552071, &mut starts).await;
    assert_ne!(switched_path, old_wt);
    assert!(switched_wt && restored_worktree_belongs_to_parent(&other_repo, &switched_path));

    crate::services::agy_acp::ENABLED.store(prev_enabled, Ordering::Relaxed);
    pool.close().await;
    db.drop().await;
    Ok(())
}
