//! Restart recovery of a Claude inflight row against the host evidence it reads first.

use poise::serenity_prelude::ChannelId;

use std::sync::Arc;

use crate::services::discord::host_teardown_fixture_test_host::shared_on;
use crate::services::discord::host_teardown_gate::test_support::{
    Stored, busy_turn, channel_key, seed,
};
use crate::services::discord::inflight;
use crate::services::discord::recovery_engine::o_cut_recorder;
use crate::services::discord::recovery_engine::restore_inflight::restore_inflight_turns;
use crate::services::provider::ProviderKind;

#[tokio::test(flavor = "current_thread")]
async fn absent_namespace_socket_boot_recovery_admits_input_once_pg() {
    use crate::services::provider::CancelToken;
    use poise::serenity_prelude::{MessageId, UserId};
    use std::os::unix::fs::PermissionsExt;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy_output = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let fake = tempfile::tempdir().unwrap();
    let socket = fake.path().join("missing.sock");
    let binary = fake.path().join("tmux");
    std::fs::write(&binary, format!(
        "#!/bin/sh\necho \"$*\" >> '{}/calls'\necho 'error connecting to {} (No such file or directory)' >&2\nexit 1\n",
        fake.path().display(), socket.display()
    )).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut paths = vec![fake.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path = std::env::join_paths(paths).unwrap();
    let _path = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "PATH",
        std::path::Path::new(&path),
    );
    let _tmux = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "TMUX",
        std::ffi::OsStr::new(&format!("{},4242,0", socket.display())),
    );
    assert!(
        !socket.exists(),
        "the namespace socket is physically absent"
    );

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(1_479_671_301_776_700_001);
    let name = "fixture-absent-socket";
    let key = channel_key(&shared, name);
    seed(&pool, &key, name, channel.get(), Stored::Legacy).await;
    busy_turn(&shared, channel, name).await;
    assert!(inflight::load_inflight_state_read_only(&provider, channel.get()).is_some());
    let mut foreign_rows = Vec::new();
    for (offset, host, node) in [
        (10, "Mac-mini", "mac-mini-release"),
        (11, "win-desktop", "wsl-release"),
    ] {
        let id = channel.get() + offset;
        let foreign_key = format!("claude/{}/{host}:fixture-foreign", shared.token_hash);
        seed(&pool, &foreign_key, "fixture-foreign", id, Stored::Legacy).await;
        sqlx::query("UPDATE sessions SET instance_id = $1 WHERE session_key = $2")
            .bind(node)
            .bind(&foreign_key)
            .execute(&pool)
            .await
            .unwrap();
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            id,
            None,
            7,
            id + 1,
            id + 2,
            "foreign turn".into(),
            None,
            Some("fixture-foreign".into()),
            None,
            None,
            0,
        );
        row.session_key = Some(foreign_key);
        row.host_locator = Some(
            serde_json::from_value(serde_json::json!({
                "host_kind": "tmux", "host_session_id": "fixture-foreign", "execution_node": node,
            }))
            .unwrap(),
        );
        inflight::save_inflight_state_create_new(&row).unwrap();
        foreign_rows.push(row);
    }
    let discord = o_cut_recorder::start(channel.get()).await;

    restore_inflight_turns(&discord.http, &shared, &provider).await;

    for old in foreign_rows {
        let kept = inflight::load_inflight_state_read_only(&provider, old.channel_id)
            .expect("mini and WSL inflight rows are protected");
        assert_eq!(kept.user_msg_id, old.user_msg_id);
        assert_eq!(kept.host_locator, old.host_locator);
    }

    let calls = std::fs::read_to_string(fake.path().join("calls")).unwrap();
    assert!(
        calls.contains("has-session"),
        "boot must reach the real has-session command: {calls}"
    );
    assert!(
        inflight::load_inflight_state_read_only(&provider, channel.get()).is_none(),
        "boot must retire the old row on an absent namespace socket"
    );
    let input = MessageId::new(channel.get() + 20);
    let mut admitted = 0;
    for _ in 0..2 {
        if crate::services::discord::mailbox_try_start_turn(
            &shared,
            channel,
            Arc::new(CancelToken::new()),
            UserId::new(7),
            input,
        )
        .await
        {
            admitted += 1;
        }
    }
    assert_eq!(
        admitted, 1,
        "the same input claims the channel exactly once"
    );
    let next = inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        7,
        input.get(),
        input.get() + 1,
        "same input".into(),
        None,
        Some(name.into()),
        None,
        None,
        0,
    );
    inflight::save_inflight_state_create_new(&next).unwrap();
    assert!(matches!(
        inflight::save_inflight_state_create_new(&next),
        Err(inflight::CreateNewInflightError::AlreadyExists)
    ));
    assert_eq!(
        inflight::load_inflight_state_read_only(&provider, channel.get())
            .unwrap()
            .user_msg_id,
        input.get()
    );
    assert!(
        !discord.contents().is_empty(),
        "the existing recovery notice path ran"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn runtime_kind_skip_warns_and_notifies_once_pg() {
    use crate::services::session_host::test_support::{
        InjectedLivenessGuard, InjectedPresenceGuard,
    };
    use crate::services::session_host::{HostLiveness, HostPresence, HostSessionRef};
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use tracing::instrument::WithSubscriber;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy_output = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let fake = tempfile::tempdir().unwrap();
    let binary = fake.path().join("tmux");
    std::fs::write(
        &binary,
        "#!/bin/sh\n[ \"$1\" = -u ] && shift\ncase \"$1\" in\nlist-panes) echo 0 ;;\ncapture-pane) echo pane ;;\nesac\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _path =
        crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(fake.path());

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let channel = 1_479_671_301_387_151_000;
    let discord = o_cut_recorder::start(channel).await;
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(crate::logging::DEFAULT_TRACING_DIRECTIVE)
        .with_ansi(false)
        .with_writer(Arc::new(log.reopen().unwrap()))
        .finish();
    let dispatch = tracing::Dispatch::new(subscriber);

    let snapshot_at_offset = |offset| {
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            7,
            0,
            0,
            "private input fixture".into(),
            None,
            None,
            None,
            None,
            offset,
        );
        row.full_response = "private response fixture".into();
        serde_json::to_value(&row).unwrap()
    };
    let mut unknown = snapshot_at_offset(0);
    unknown["runtime_kind"] = json!("future-runtime-fixture");
    let mut forward = snapshot_at_offset(100);
    forward.as_object_mut().unwrap().remove("runtime_kind");
    forward["version"] = json!(inflight::inflight_state_version() + 1);
    let root = inflight::inflight_runtime_root().unwrap();
    let path = inflight::inflight_state_path(&root, &provider, channel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut observed = Vec::new();
    for snapshot in [&unknown, &unknown, &forward] {
        std::fs::write(&path, snapshot.to_string()).unwrap();
        restore_inflight_turns(&discord.http, &shared, &provider)
            .with_subscriber(dispatch.clone())
            .await;
        assert!(!path.exists(), "recovery retires the incompatible row");
        let count = std::fs::read_to_string(log.path())
            .unwrap()
            .lines()
            .filter(|line| {
                line.contains("WARN")
                    && line.contains("recovery_runtime_kind_unknown_skip")
                    && line.contains(&format!("channel_id={channel}"))
                    && line.contains("provider=\"claude\"")
            })
            .count();
        let notices: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM message_outbox WHERE source = 'lifecycle_notifier' AND target = $1 ORDER BY id",
        )
        .bind(format!("channel:{channel}"))
        .fetch_all(&pool)
        .await
        .unwrap();
        observed.push((count, notices));
    }
    let counts: Vec<_> = observed
        .iter()
        .map(|(warns, rows)| (*warns, rows.len()))
        .collect();
    assert_eq!(counts, [(1, 1), (2, 1), (3, 2)], "(WARNs, outbox rows)");
    assert_eq!(
        observed[0].1, observed[1].1,
        "a rescan keeps the same outbox row"
    );
    assert!(
        discord.contents().is_empty(),
        "skip publishes no recovery body"
    );

    for (index, kind) in ["legacy_tmux_wrapper", "process_backend"]
        .iter()
        .enumerate()
    {
        let retired = ChannelId::new(channel + 20 + index as u64);
        let name = provider.build_tmux_session_name(&format!("retired-{kind}"));
        let key = channel_key(&shared, &name);
        seed(&pool, &key, &name, retired.get(), Stored::Legacy).await;
        let session = HostSessionRef::tmux(&name);
        let (liveness, presence) = if index == 0 {
            (HostLiveness::Live, HostPresence::Present)
        } else {
            (HostLiveness::DeadOrAbsent, HostPresence::Missing)
        };
        let _pane = InjectedLivenessGuard::set(session, liveness);
        let _presence = InjectedPresenceGuard::set(session, presence);
        busy_turn(&shared, retired, &name).await;
        let path = inflight::inflight_state_path(&root, &provider, retired.get());
        let mut row: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let output = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(output.path(), r#"{"type":"assistant","text":"private"}"#).unwrap();
        let unread = std::time::SystemTime::UNIX_EPOCH;
        output
            .as_file()
            .set_times(std::fs::FileTimes::new().set_accessed(unread))
            .unwrap();
        let fifo = tempfile::NamedTempFile::new().unwrap();
        row["runtime_kind"] = json!(kind);
        row["output_path"] = json!(output.path());
        row["input_fifo_path"] = json!(fifo.path());
        std::fs::write(&path, row.to_string()).unwrap();
        restore_inflight_turns(&discord.http, &shared, &provider).await;
        assert!(!path.exists(), "{kind} must settle");
        assert_eq!(
            output.as_file().metadata().unwrap().accessed().unwrap(),
            unread
        );
        assert!(shared.tmux_watchers.get(&retired).is_none());
        assert!(!shared.core.lock().await.sessions.contains_key(&retired));
        assert!(
            crate::services::discord::mailbox_snapshot(&shared, retired)
                .await
                .active_user_message_id
                .is_none()
        );
    }

    let control = ChannelId::new(channel + 10);
    let name = provider.build_tmux_session_name("runtime-kind-skip-legacy-control");
    let key = channel_key(&shared, &name);
    seed(&pool, &key, &name, control.get(), Stored::Legacy).await;
    let session = HostSessionRef::tmux(&name);
    let _pane = InjectedLivenessGuard::set(session, HostLiveness::Live);
    let _presence = InjectedPresenceGuard::set(session, HostPresence::Present);
    busy_turn(&shared, control, &name).await;
    let transcript = tempfile::NamedTempFile::new().unwrap();
    let path = inflight::inflight_state_path(&root, &provider, control.get());
    let mut legacy: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("runtime_kind");
    legacy["version"] = json!(7);
    legacy["output_path"] = json!(transcript.path());
    std::fs::write(&path, legacy.to_string()).unwrap();

    restore_inflight_turns(&discord.http, &shared, &provider).await;
    assert!(
        path.exists(),
        "the reattached legacy turn keeps its inflight row"
    );
    assert!(shared.core.lock().await.sessions.contains_key(&control));
    let notices: Vec<(String, String)> = sqlx::query_as(
        "SELECT target, session_notice->>'content' FROM message_outbox
         WHERE source = 'lifecycle_notifier' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(notices.len(), 4, "only incompatible rows stage a notice");
    for ((target, content), expected) in
        notices
            .into_iter()
            .zip([channel, channel, channel + 20, channel + 21])
    {
        assert_eq!(target, format!("channel:{expected}"));
        assert!(content.starts_with("-# ") && content.contains("요청을 다시 보내"));
        assert!(!content.contains("private"));
    }
    if let Some(watcher) = shared.tmux_watchers.get(&control) {
        watcher
            .cancel
            .store(true, std::sync::atomic::Ordering::Release);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn restart_recovers_existing_turn_when_host_appears_on_recheck_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::session_host::test_support::{
        InjectedLivenessGuard, InjectedPresenceGuard,
    };
    use crate::services::session_host::{HostLiveness, HostPresence, HostSessionRef};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy_output = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let channel = ChannelId::new(1_479_671_301_776_700_090);
    let provider = ProviderKind::Codex;
    shared.settings.write().await.provider = provider.clone();
    let channel_name = "boot-host-recheck-cdx";
    let name = provider.build_tmux_session_name(channel_name);
    let session = HostSessionRef::tmux(&name);
    let _presence =
        InjectedPresenceGuard::sequence(session, [HostPresence::Missing, HostPresence::Present]);
    let _pane = InjectedLivenessGuard::set(session, HostLiveness::Live);
    let key = crate::services::discord::adk_session::build_namespaced_session_key(
        &shared.token_hash,
        &provider,
        &name,
    );
    seed(&pool, &key, &name, channel.get(), Stored::Legacy).await;
    let transcript = tempfile::NamedTempFile::new().unwrap();
    let mut row = inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        Some(channel_name.into()),
        7,
        channel.get() + 1,
        channel.get() + 2,
        "restore original turn".into(),
        None,
        Some(name),
        Some(transcript.path().display().to_string()),
        None,
        0,
    );
    row.born_generation = 0;
    row.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
    row.session_key = Some(key.clone());
    inflight::save_inflight_state_create_new(&row).unwrap();
    let discord = o_cut_recorder::start(channel.get()).await;

    restore_inflight_turns(&discord.http, &shared, &provider).await;

    let watcher = shared.tmux_watchers.get(&channel).unwrap_or_else(|| {
        panic!(
            "reattach the original turn; notices: {:?}",
            discord.contents()
        )
    });
    assert_eq!(watcher.output_path, row.output_path.as_deref().unwrap());
    drop(watcher);
    let kept = inflight::load_inflight_state_read_only(&provider, channel.get())
        .expect("the turn stays in flight");
    assert_eq!(kept.user_msg_id, row.user_msg_id);
    assert!(!kept.terminal_delivery_completed());
    assert!(discord.contents().is_empty(), "no interruption notice");
    let terminations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM session_termination_events WHERE session_key = $1",
    )
    .bind(&key)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(terminations, 0, "no termination audit for a recovered turn");
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn agy_drain_restart_closes_the_turn_once_without_posting_partial_output_pg() {
    use crate::domain::lifecycle::InflightRestartMode;
    use crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids;
    use crate::services::discord::recovery_engine::interrupted_recovery_message_for_test;
    use crate::services::discord::settings::{
        BotChannelRoutingGuardFailure, validate_bot_channel_routing,
    };
    use crate::services::discord::{make_shared_data_for_tests_with_storage, runtime_store};
    use crate::services::observability::events::test_capture;
    use crate::services::session_host::test_support::InjectedPresenceGuard;
    use crate::services::session_host::{HostPresence, HostSessionRef};
    use crate::services::turn_host::TurnHost;
    use crate::test_support::wait::{WAIT_CAP, poll_within};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Antigravity;
    let org = runtime_store::org_schema_path().unwrap();
    for (channel, name, partial, unbind) in [
        (1_479_833_900_000_000_001, "restart-fixture-ag", "", false),
        (
            1_479_833_900_000_000_002,
            "restart-fixture-ag",
            "unfinished stream",
            false,
        ),
        (
            1_479_833_900_000_000_003,
            "restart-alias",
            "interrupted answer",
            true,
        ),
    ] {
        let inferred = provider.build_tmux_session_name(name);
        let _absent =
            InjectedPresenceGuard::set(HostSessionRef::tmux(&inferred), HostPresence::Missing);
        if unbind {
            std::fs::create_dir_all(org.parent().unwrap()).unwrap();
            let schema = serde_json::json!({
                "version": 1,
                "agents": {"fixture": {"display_name": "Fixture", "provider": "antigravity"}},
                "channels": {"by_id": {channel.to_string(): {"agent": "fixture"}}}
            });
            std::fs::write(&org, serde_yaml::to_string(&schema).unwrap()).unwrap();
            assert_eq!(
                crate::services::discord::settings::resolve_role_binding(
                    ChannelId::new(channel),
                    Some(name)
                )
                .unwrap()
                .provider,
                Some(provider.clone())
            );
        }
        let _outgoing = runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let message = channel + 10;
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            channel,
            Some(name.into()),
            7,
            message,
            channel + 20,
            "prompt".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.session_key = Some(format!("antigravity/fixture/{inferred}"));
        inflight::stamp_process_driver_start(
            &mut row,
            &TurnHost::Tmux,
            inflight::StartEntry::DiscordIntake,
        );
        if !partial.is_empty() && !unbind {
            row.logical_channel_id = Some(channel - 1);
            row.thread_id = Some(channel);
        }
        row.full_response = partial.into();
        inflight::save_inflight_state_create_new(&row).unwrap();
        let report = inflight::mark_restart_mode_blocking(
            provider.clone(),
            InflightRestartMode::DrainRestart,
        )
        .await;
        assert_eq!(report.marked, 1);
        let marked = inflight::load_inflight_state_read_only(&provider, channel).unwrap();
        assert_eq!(marked.restart_mode, Some(InflightRestartMode::DrainRestart));
        let notice = interrupted_recovery_message_for_test("");
        let _replacement = runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = runtime_store::process_generation();
        shared.settings.write().await.provider = provider.clone();
        let discord = o_cut_recorder::start(channel).await;
        if unbind {
            std::fs::write(&org, "version: 1\nagents: {}\n").unwrap();
            shared.settings.write().await.agent = Some("other".into());
            Box::pin(restore_inflight_turns(&discord.http, &shared, &provider)).await;
            assert!(inflight::load_inflight_state_read_only(&provider, channel).is_some());
            assert!(discord.contents().is_empty());
            let mut settings = shared.settings.write().await;
            settings.agent = None;
            assert_eq!(
                validate_bot_channel_routing(
                    &settings,
                    &provider,
                    ChannelId::new(channel),
                    Some(name),
                    false
                ),
                Err(BotChannelRoutingGuardFailure::ProviderMismatch)
            );
        }
        let (_, events) = test_capture::capture_async(async {
            for _ in 0..2 {
                Box::pin(restore_inflight_turns(&discord.http, &shared, &provider)).await;
            }
        })
        .await;
        assert!(
            inflight::load_inflight_state_read_only(&provider, channel).is_none(),
            "channel={channel} events={events:?} calls={:?}",
            discord.calls()
        );
        let turn = crate::db::turns::discord_turn_id(channel, message);
        let outcome: String =
            sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id = $1")
                .bind(&turn)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(outcome, "failed");
        let finished: Vec<_> = events
            .iter()
            .filter(|e| e.event_type == "turn_finished" && e.payload["turn_id"] == turn)
            .collect();
        assert_eq!(finished.len(), 1, "{events:?}");
        assert_eq!(finished[0].payload["status"], "failed");
        assert!(!events.iter().any(|e| e.event_type == "relay_delivery"));
        poll_within(
            async || {
                (!discord.contents().is_empty())
                    .then_some(())
                    .ok_or_else(|| "missing interruption notice".to_owned())
            },
            WAIT_CAP,
            "agy restart notice",
        )
        .await
        .unwrap();
        assert_eq!(discord.contents(), [notice]);
        assert!(discord.calls().iter().any(|call| {
            call.route
                .ends_with(&format!("/channels/{channel}/messages"))
                && call.route.starts_with("POST ")
        }));
        assert!(!settled_user_msg_ids(&provider, channel).contains(&message));
    }
    pool.close().await;
    db.drop().await;
}
