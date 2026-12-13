use crate::services::discord::adk_session;
use crate::services::discord::session_locator::{
    RegistrationScope, candidates, channel_key, created, observe_old_for_tests,
};
use crate::services::discord::session_locator_fixture_test_support::{
    PromotionRig, SessionCleanup,
};
use crate::services::platform::tmux::session_inventory::test_support::ChannelNamespace;
use crate::services::provider::ProviderKind;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use std::sync::Arc;

#[tokio::test]
async fn key_promotion_created_incarnation_and_candidate_seams_pg() {
    let rig = PromotionRig::new(81190301).await;
    let keys = candidates(
        Some(&rig.pool),
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        "unrelated-preferred-name",
        Some(rig.channel.get()),
    )
    .unwrap();
    assert_eq!(keys[0], rig.key);
    let alias: i64 =
        sqlx::query_scalar("SELECT session_id FROM session_key_aliases WHERE session_key=$1")
            .bind(&rig.old)
            .fetch_one(&rig.pool)
            .await
            .unwrap();
    assert_eq!(alias, rig.id);
    let legacy = adk_session::build_legacy_session_key(&rig.name);
    sqlx::query("UPDATE sessions SET session_key=$1 WHERE id=$2")
        .bind(&legacy)
        .bind(rig.id)
        .execute(&rig.pool)
        .await
        .unwrap();
    let scope = RegistrationScope::enter(
        Some(&rig.pool),
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        rig.channel.get(),
        Some(&rig.name),
        Some("new"),
        Some(false),
    )
    .unwrap();
    assert!(
        rig.present(),
        "alternate wire format must keep the live execution"
    );
    assert_eq!(
        candidates(
            Some(&rig.pool),
            &rig.shared.token_hash,
            &ProviderKind::Claude,
            "another-preference",
            Some(rig.channel.get())
        )
        .unwrap()[0],
        legacy
    );
    drop(scope);
    rig.finish().await;
}

#[tokio::test]
async fn key_promotion_current_primary_force_kill_has_physical_effect_pg() {
    // Asked by the current primary or by the kept alias, the stop ends the one live session.
    for (channel, alias) in [(81190302, false), (81190312, true)] {
        let rig = PromotionRig::new(channel).await;
        let before = rig.queue().await;
        let state = rig.app_state();
        let result = crate::services::dispatched_sessions::force_kill_session(
            axum::extract::State(state),
            Default::default(),
            axum::extract::Path(rig.asked(alias).to_owned()),
            axum::Json(crate::services::dispatched_sessions::ForceKillOptions {
                cli_legacy_only: true,
                retry: false,
                reason: Some("manual: isolated stop".into()),
            }),
        )
        .await;
        assert_eq!(result.0, axum::http::StatusCode::OK, "{:?}", result.1);
        assert!(
            rig.others().is_empty(),
            "alias={alias}: the new session must end and none may start: {:?}",
            rig.others()
        );
        assert_eq!(rig.status().await, "disconnected", "alias={alias}");
        rig.assert_queue(&before).await;
        rig.finish().await;
    }
}

#[tokio::test]
async fn key_promotion_current_primary_queue_cancel_preserves_input_pg() {
    let rig = PromotionRig::new(81190303).await;
    let before = rig.queue().await;
    sqlx::query("INSERT INTO task_dispatches(id,status) VALUES ('s2-dispatch','dispatched')")
        .execute(&rig.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET active_dispatch_id='s2-dispatch', status='turn_active', thread_channel_id=channel_id WHERE id=$1")
        .bind(rig.id)
        .execute(&rig.pool)
        .await
        .unwrap();
    crate::services::queue::QueueService::new(Some(rig.pool.clone()))
        .cancel_dispatch(Some(&rig.registry), "s2-dispatch")
        .await
        .unwrap();
    assert!(
        rig.root.path().join("interrupt.received").exists(),
        "the wrapper must receive the real interrupt"
    );
    assert!(
        !rig.present(),
        "queue cancel must end the new physical session"
    );
    rig.assert_queue(&before).await;
    rig.finish().await;
}

#[tokio::test]
async fn key_promotion_current_primary_thread_gc_keeps_live_thread_pg() {
    let rig = PromotionRig::new(81190304).await;
    sqlx::query("UPDATE sessions SET status='idle', thread_channel_id='81190304', last_heartbeat=NOW()-INTERVAL '2 hours' WHERE id=$1").bind(rig.id).execute(&rig.pool).await.unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = calls.clone();
    let name = rig.name.clone();
    let current = rig.key.clone();
    let deleted = crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_with_probe_pg(
        &rig.pool,
        move |key| {
            assert_eq!(key, current);
            observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let presence = crate::services::platform::tmux::session_presence(&name);
            async move { presence }
        },
    )
    .await;
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "must probe the new actual name"
    );
    assert!(deleted.is_empty());
    assert!(rig.present());
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions WHERE id=$1 AND thread_channel_id='81190304'",
    )
    .bind(rig.id)
    .fetch_one(&rig.pool)
    .await
    .unwrap();
    assert_eq!(count, 1, "protected thread row survives");
    rig.finish().await;
}

#[tokio::test]
async fn key_promotion_live_and_foreign_namespace_keep_primary_and_execution_pg() {
    let mut rig = PromotionRig::new(81190306).await;
    let before: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE id=$1")
            .bind(rig.id)
            .fetch_one(&rig.pool)
            .await
            .unwrap();
    let pid = rig.pane_pid();
    assert!(!observe_old_for_tests(rig.id, &rig.key, rig.channel.get()));
    let preferred = adk_session::build_namespaced_session_key(
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        "other-preferred",
    );
    assert_eq!(
        channel_key(
            &rig.shared,
            &ProviderKind::Claude,
            rig.channel.get(),
            preferred.clone()
        )
        .await,
        Some(rig.key.clone())
    );
    assert!(
        RegistrationScope::enter(
            Some(&rig.pool),
            &rig.shared.token_hash,
            &ProviderKind::Claude,
            rig.channel.get(),
            Some("other-preferred"),
            Some("other"),
            Some(false)
        )
        .is_err()
    );
    use std::os::unix::fs::PermissionsExt;
    let failed_probe = rig.root.path().join("failed-inventory");
    std::fs::write(&failed_probe, "#!/bin/sh\nexit 2\n").unwrap();
    std::fs::set_permissions(&failed_probe, std::fs::Permissions::from_mode(0o700)).unwrap();
    let failed =
        crate::services::platform::tmux::session_inventory::test_support::ChannelCommand::new(
            rig.channel.get(),
            failed_probe,
        );
    assert_eq!(
        channel_key(
            &rig.shared,
            &ProviderKind::Claude,
            rig.channel.get(),
            preferred.clone()
        )
        .await,
        Some(rig.key.clone())
    );
    assert_eq!(pid, rig.pane_pid());
    drop(failed);
    let other_socket = rig.root.path().join("another.sock");
    let displaced = std::mem::replace(
        &mut rig._namespace,
        ChannelNamespace::new(81190399, other_socket.clone()),
    );
    drop(displaced);
    let other = ChannelNamespace::new(rig.channel.get(), other_socket);
    assert_eq!(
        channel_key(
            &rig.shared,
            &ProviderKind::Claude,
            rig.channel.get(),
            preferred
        )
        .await,
        Some(rig.key.clone())
    );
    drop(other);
    assert_eq!(pid, rig.pane_pid());
    let after: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE id=$1")
            .bind(rig.id)
            .fetch_one(&rig.pool)
            .await
            .unwrap();
    assert_eq!(after, before);
    rig.finish().await;
}

#[tokio::test]
async fn key_promotion_synthetic_scope_does_not_publish_canonical_registration_pg() {
    let rig = PromotionRig::new(81190307).await;
    let before: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE id=$1")
            .bind(rig.id)
            .fetch_one(&rig.pool)
            .await
            .unwrap();
    let scope = RegistrationScope::enter(
        Some(&rig.pool),
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        rig.channel.get(),
        Some("synthetic-isolated"),
        Some("synthetic"),
        None,
    )
    .unwrap();
    let context = BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
        tmux_session: "synthetic-isolated".into(),
        channel_id: Some(rig.channel.get()),
        owner_runtime_root: rig.root.path().display().to_string(),
        host: None,
        expected_native_session_id: None,
        launch_mode: "scheduled".into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    };
    created(&context).unwrap();
    drop(scope);
    let after: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE id=$1")
            .bind(rig.id)
            .fetch_one(&rig.pool)
            .await
            .unwrap();
    assert_eq!(after, before);
    assert!(rig.present());
    rig.finish().await;
}

#[tokio::test]
async fn key_promotion_registration_conflict_keeps_replaced_incarnation_pg() {
    let rig = PromotionRig::new(81190309).await;
    let server_pid = || {
        let output = rig.raw(&["display-message", "-p", "#{pid}"]);
        assert!(output.status.success());
        output.stdout
    };
    let original_server_pid = server_pid();
    sqlx::query("UPDATE sessions SET status='idle' WHERE id=$1")
        .bind(rig.id)
        .execute(&rig.pool)
        .await
        .unwrap();
    assert!(!observe_old_for_tests(rig.id, &rig.key, rig.channel.get()));
    assert!(
        rig.raw(&["kill-session", "-t", &format!("={}", rig.name)])
            .status
            .success()
    );
    assert!(observe_old_for_tests(rig.id, &rig.key, rig.channel.get()));
    let name = format!("s2-successor-{}", rig.channel.get());
    let _cleanup = SessionCleanup {
        program: rig.program.clone(),
        names: vec![name.clone()],
    };
    let scope = RegistrationScope::enter(
        Some(&rig.pool),
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        rig.channel.get(),
        Some(&name),
        Some("racing-a"),
        Some(false),
    )
    .unwrap();
    let prepare = || {
        PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: name.clone(),
            channel_id: Some(rig.channel.get()),
            owner_runtime_root: session_host::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap()
    };
    let launch = |incarnation: &str, prepared: &PreparedIncarnation| {
        let identity = prepared
            .tmux_identity()
            .unwrap()
            .environment_assignment()
            .unwrap();
        let output = rig.raw(&["new-session", "-d", "-s", &name, "-e", &identity, "cat"]);
        assert!(
            output.status.success(),
            "tmux new-session launch {incarnation} failed: status={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        crate::services::tmux_common::write_tmux_owner_marker(&name).unwrap();
        session_host::record_tmux_host_marker(&name);
        crate::services::tmux_common::spawn_markers::stamp_spawn_markers(&name, Some(prepared))
    };
    let a = prepare();
    let stamped_a = launch("a", &a);
    assert!(stamped_a.is_ok());
    let a_pid = rig
        .raw(&[
            "display-message",
            "-p",
            "-t",
            &format!("={name}:"),
            "#{pane_pid}",
        ])
        .stdout;
    assert!(
        rig.raw(&["kill-session", "-t", &format!("={name}")])
            .status
            .success()
    );
    let b = prepare();
    let isolated = RegistrationScope::enter(
        Some(&rig.pool),
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        rig.channel.get(),
        Some(&name),
        Some("replacement"),
        None,
    )
    .unwrap();
    b.finish_spawn(launch("b", &b)).unwrap();
    drop(isolated);
    let b_pid = rig
        .raw(&[
            "display-message",
            "-p",
            "-t",
            &format!("={name}:"),
            "#{pane_pid}",
        ])
        .stdout;
    assert!(!b_pid.is_empty());
    assert_ne!(a_pid, b_pid);
    assert_eq!(
        server_pid(),
        original_server_pid,
        "the fixture server must survive session replacement"
    );
    sqlx::query(
        "UPDATE sessions SET active_turn_nonce='replacement', status='turn_active' WHERE id=$1",
    )
    .bind(rig.id)
    .execute(&rig.pool)
    .await
    .unwrap();
    let before: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE id=$1")
            .bind(rig.id)
            .fetch_one(&rig.pool)
            .await
            .unwrap();
    let refusal = a.finish_spawn(stamped_a).unwrap_err();
    assert!(
        refusal.starts_with("Held(registration_refused):"),
        "{refusal}"
    );
    let after: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE id=$1")
            .bind(rig.id)
            .fetch_one(&rig.pool)
            .await
            .unwrap();
    assert_eq!(before, after, "actor CAS must roll back every DB change");
    assert!(
        rig.raw(&["has-session", "-t", &format!("={name}")])
            .status
            .success(),
        "a refused stale registration must not kill its replacement incarnation"
    );
    drop(scope);
    drop(_cleanup);
    rig.finish().await;
}
