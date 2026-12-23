use crate::services::discord::adk_session;
use crate::services::discord::session_locator::{
    PreparedRegistration, RegistrationScope, candidates, channel_key, created,
    observe_old_for_tests,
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
    .await
    .unwrap();
    assert_eq!(keys[0], rig.key);
    let closed = sqlx::postgres::PgPoolOptions::new()
        .connect_with((*rig.pool.connect_options()).clone())
        .await
        .unwrap();
    closed.close().await;
    assert!(
        candidates(
            Some(&closed),
            &rig.shared.token_hash,
            &ProviderKind::Claude,
            &rig.name,
            Some(rig.channel.get()),
        )
        .await
        .is_err(),
        "the locator must not open another pool when its authoritative pool is closed"
    );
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
    let registration = PreparedRegistration::discover(
        Some(&rig.pool),
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        rig.channel.get(),
        Some(&rig.name),
        Some("new"),
        Some(false),
    )
    .await
    .unwrap();
    let scope = registration.enter();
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
        .await
        .unwrap()[0],
        legacy
    );
    drop(scope);
    rig.finish().await;
}

#[tokio::test]
async fn key_promotion_current_primary_force_kill_has_physical_effect_pg() {
    for (channel, alias) in [
        (1_481_190_302_000_000_000, false),
        (1_481_190_312_000_000_000, true),
    ] {
        let mut rig = PromotionRig::for_thread(channel).await;
        let alias_pane = format!("s2-old-{channel}");
        let nearby_pane = format!("{}-neighbor", rig.name);
        rig.start(&alias_pane, None);
        rig.start(&nearby_pane, None);
        let alias_pid = rig.pane_pid_for(&alias_pane);
        let nearby_pid = rig.pane_pid_for(&nearby_pane);
        let before = rig.queue().await;
        let state = rig.app_state();
        let (status, axum::Json(body)) = crate::services::dispatched_sessions::force_kill_session(
            axum::extract::State(state),
            Default::default(),
            axum::extract::Path(rig.asked(alias).to_owned()),
            axum::Json(crate::services::dispatched_sessions::ForceKillOptions {
                reason: Some("manual: isolated stop".into()),
            }),
            Default::default(),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["tmux_killed"], true, "alias={alias}");
        assert_eq!(body["queue_preserved"], true, "alias={alias}");
        assert!(!rig.present(), "alias={alias}: target pane must end");
        let mut present = rig.others();
        present.sort();
        let mut expected = vec![alias_pane.clone(), nearby_pane.clone()];
        expected.sort();
        assert_eq!(present, expected, "alias={alias}: no other pane may change");
        assert_eq!(rig.pane_pid_for(&alias_pane), alias_pid);
        assert_eq!(rig.pane_pid_for(&nearby_pane), nearby_pid);
        assert_eq!(rig.status().await, "disconnected", "alias={alias}");
        rig.assert_queue(&before).await;
        let name = rig.name.clone();
        rig.start(&name, None);
        assert!(
            rig.present(),
            "alias={alias}: successor can use the same name"
        );
        rig.assert_queue(&before).await;
        rig.finish().await;
    }
}

#[tokio::test]
async fn key_promotion_current_primary_thread_gc_keeps_live_thread_pg() {
    let rig = PromotionRig::new(81190304).await;
    sqlx::query("UPDATE sessions SET status='idle', thread_channel_id='81190304', last_heartbeat=NOW()-INTERVAL '2 hours' WHERE id=$1").bind(rig.id).execute(&rig.pool).await.unwrap();
    let probed_live_key = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = probed_live_key.clone();
    let name = rig.name.clone();
    let current = rig.key.clone();
    let deleted = crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_with_probe_pg(
        &rig.pool,
        move |key| {
            assert_eq!(key, current);
            observed.store(true, std::sync::atomic::Ordering::SeqCst);
            let presence = crate::services::platform::tmux::session_presence(&name);
            async move { presence }
        },
    )
    .await;
    assert!(
        probed_live_key.load(std::sync::atomic::Ordering::SeqCst),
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
    let pool = rig.pool.clone();
    let hash = rig.shared.token_hash.clone();
    let channel = rig.channel.get();
    let refused = tokio::task::spawn_blocking(move || {
        RegistrationScope::enter_for_legacy_launch(
            Some(&pool),
            &hash,
            &ProviderKind::Claude,
            channel,
            Some("other-preferred"),
            Some("other"),
            Some(false),
        )
        .is_err()
    })
    .await
    .unwrap();
    assert!(refused);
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
    let registration = PreparedRegistration::discover(
        Some(&rig.pool),
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        rig.channel.get(),
        Some("synthetic-isolated"),
        Some("synthetic"),
        None,
    )
    .await
    .unwrap();
    let scope = registration.enter();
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
    let registration = PreparedRegistration::discover(
        Some(&rig.pool),
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        rig.channel.get(),
        Some(&name),
        Some("racing-a"),
        Some(false),
    )
    .await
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
    let isolated = PreparedRegistration::discover(
        Some(&rig.pool),
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        rig.channel.get(),
        Some(&name),
        Some("replacement"),
        None,
    )
    .await
    .unwrap();
    {
        let _scope = isolated.enter();
        b.finish_spawn(launch("b", &b)).unwrap();
    }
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
    let refusal = tokio::task::spawn_blocking(move || {
        let _scope = registration.enter();
        a.finish_spawn(stamped_a)
    })
    .await
    .unwrap()
    .unwrap_err();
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
    drop(_cleanup);
    rig.finish().await;
}
