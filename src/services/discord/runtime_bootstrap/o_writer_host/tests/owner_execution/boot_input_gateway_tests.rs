use super::*;
use crate::services::discord::router;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use axum::response::IntoResponse;

#[path = "unbound_gateway_tests.rs"]
mod unbound_gateway_tests;

async fn prepare_gateway(f: &Fixture) {
    let channel = serenity::ChannelId::new(f.channel);
    {
        let mut settings = f.shared.settings.write().await;
        settings.owner_user_id = Some(7);
        settings.allow_all_users = true;
        settings.allowed_channel_ids = vec![f.channel];
    }
    crate::services::discord::host_defer_gate::tests::map_channel(&f.shared, channel, BOOT_GATEWAY)
        .await;
    let ctx = f
        .shared
        .http
        .cached_serenity_ctx
        .get()
        .expect("real mock Gateway context");
    assert!(
        crate::services::discord::provider_handles_channel(
            ctx,
            &ProviderKind::Claude,
            &f.shared.settings.read().await.clone(),
            channel,
        )
        .await,
        "the native gateway must pass provider routing"
    );
    assert_eq!(
        crate::services::discord::resolve_runtime_channel_binding_status(
            &ctx.http,
            &ProviderKind::Claude,
            channel
        )
        .await,
        crate::services::discord::RuntimeChannelBindingStatus::Owned
    );
    assert!(
        crate::services::discord::check_auth(
            serenity::UserId::new(7),
            "boot-user",
            &f.shared,
            "test-token",
        )
        .await,
        "a missing authorization setup must not turn recovery into a zero-selection pass"
    );
    assert!(f.shared.restart.reconcile_done.load(Ordering::SeqCst));
    assert!(!f.shared.restart.restart_pending.load(Ordering::SeqCst));
    assert!(
        !crate::services::discord::mailbox_probe::mailbox_has_active_turn(&f.shared, channel).await
    );
    assert!(f.disk().is_empty());
    assert!(matches!(
        for_input_placement("claude", f.channel).await,
        IntakeRoute::Hold(_)
    ));
}

fn gateway_message(f: &Fixture) -> serenity::FullEvent {
    let request = f.request();
    let mut message = discord_mock::user_message(f.message, &request.user_text);
    message.channel_id = request.channel_id;
    message.author.id = request.request_owner;
    message.author.name = request.request_owner_name;
    serenity::FullEvent::Message {
        new_message: message,
    }
}

async fn deliver_gateway(f: &Fixture, event: &serenity::FullEvent) {
    let ctx = f
        .shared
        .http
        .cached_serenity_ctx
        .get()
        .expect("real mock Gateway context");
    let data = f.gateway_data();
    tokio::time::timeout(
        Duration::from_secs(10),
        Box::pin(router::handle_event(ctx, event, &data)),
    )
    .await
    .expect("the native FullEvent must finish admission")
    .unwrap();
}

async fn resumed_unpublished_home(
    f: &Fixture,
) -> (tokio::sync::oneshot::Sender<()>, impl Sized + use<>) {
    prepare_gateway(f).await;
    let (resumed, publish) = host::process_readiness().pause_publication_for_test(f.channel);
    f.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), resumed)
        .await
        .unwrap()
        .unwrap();
    let home = select(&ProviderKind::Claude, f.channel, "mac-a", "mac-a");
    let boot = cutover::boot_snapshot()
        .unwrap()
        .adopted(crate::services::tui_o::channel_policy::Adoption::Committed);
    (publish, (cutover::test_override::force_boot(boot), home))
}

#[tokio::test(flavor = "current_thread")]
async fn first_gateway_input_between_actor_resume_and_writer_publication_is_delivered_once_pg() {
    scenario("boot_input_gateway_tests::first_gateway_input_between_actor_resume_and_writer_publication_is_delivered_once_pg",
        73_369_879, "mac-a", |f| Box::pin(async move {
            use crate::services::tui_o::cutover::intake_route;
            let (publish, home) = resumed_unpublished_home(f).await;
            let observed = intake_route::observe_input_placement("claude", f.channel).await.unwrap();
            let event = gateway_message(f);
            assert_route_reason(f.message, "transient", "WriterStarting", deliver_gateway(f, &event)).await;
            assert_one_custody(f);
            assert!(f.gateway_posts.written_texts().iter().all(|text| !text.starts_with("⛔")));
            drop(home);
            publish.send(()).unwrap();
            release_and_assert_one_effect(f).await;
            assert!(matches!(intake_route::transient_placement("claude", f.channel, &observed),
                Some(crate::services::cluster::intake_router_hook::TransientIntake::WriterStarting)));
        })).await;
}

async fn ready_gateway(f: &Fixture) -> impl Sized + use<> {
    let hosts =
        crate::config::session_hosts::force_for_test(Some("mac-a"), &[(f.channel, "mac-a")]);
    let switch = crate::services::turn_host::force_switch_for_test(Some(true));
    prepare_gateway(f).await;
    let policy = sqlx::query("UPDATE agents SET discord_channel_id=$1, preferred_intake_node_labels=jsonb_build_array('local') WHERE id='custody-agent'")
        .bind(f.channel.to_string()).execute(f.shared.pg_pool.as_ref().unwrap()).await.unwrap();
    assert_eq!(policy.rows_affected(), 1);
    ready_for_placement(f).await;
    let workspace =
        crate::services::channel_roles::config_projection::default_workspace("custody-agent")
            .unwrap();
    std::fs::create_dir_all(workspace).unwrap();
    f.shared.turn_view_reconciler.enable_test_http_reactions();
    (hosts, switch)
}

async fn ready_thread_writer(f: &mut Fixture) -> serenity::ChannelId {
    let thread = serenity::ChannelId::new(f.channel * 10_000_000 + 1);
    f.gateway_posts.add_thread(thread.get(), f.channel);
    let ctx = f.shared.http.cached_serenity_ctx.get().unwrap();
    let serenity::Channel::Guild(guild) =
        adk_runtime::services::discord_http::admitted(thread.to_channel(&ctx.http))
            .await
            .unwrap()
    else {
        unreachable!()
    };
    let _writer = select(&ProviderKind::Claude, f.channel, "mac-a", "mac-a");
    assert!(cutover::record_thread_child(&guild, false));
    let channels = cutover::boot_ownership()
        .into_iter()
        .filter(|(id, _, _)| *id == thread.get())
        .collect();
    let writers = host::start_managed(ShadowProvider::Claude, true, channels, || {
        parts_with_rest(
            &f.shared,
            &ProviderKind::Claude,
            Some(&TuiOConfig::default()),
            Some(f.discord.http.clone()),
        )
    });
    assert_eq!(writers.len(), 1);
    f.handles.extend(writers);
    wait_for_writer(thread.get()).await;
    thread
}

async fn wait_for_writer(channel: u64) {
    crate::test_support::wait::poll_within(
        async || {
            host::channel_accepts(channel).then_some(()).ok_or_else(|| {
                format!(
                    "writer unavailable: {:?}",
                    host::channel_startup_failure(channel)
                )
            })
        },
        Duration::from_secs(5),
        "writer ready before input",
    )
    .await
    .unwrap();
}

#[derive(Clone, Copy)]
enum Stall {
    Direct(usize),
    Thread(usize),
    Parent(usize),
    Cold,
}

async fn check_stall(f: &mut Fixture, stall: Stall) {
    use crate::services::discord::{runtime_store, session_runtime};
    let _host = ready_gateway(f).await;
    let _generation = runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let mut starts = boot_probe::observe_turn_starts();
    let serenity::FullEvent::Message { mut new_message } = gateway_message(f) else {
        unreachable!()
    };
    if !matches!(stall, Stall::Direct(_)) {
        let thread = ready_thread_writer(f).await;
        let ctx = f.shared.http.cached_serenity_ctx.get().unwrap();
        new_message.channel_id = thread;
        if matches!(stall, Stall::Cold) {
            assert!(session_runtime::known_thread_parent(thread).is_none());
            assert!(
                cutover::boot_snapshot()
                    .unwrap()
                    .child(thread.get())
                    .is_none()
            );
        } else {
            assert_eq!(
                session_runtime::observe_intake_channel(&ctx.http, thread)
                    .await
                    .effective_channel_id()
                    .get(),
                f.channel
            );
        }
    }
    let ctx = f.shared.http.cached_serenity_ctx.get().unwrap();
    let channel = new_message.channel_id.get();
    let reads = discord_mock::hang_channel_reads(
        channel,
        match stall {
            Stall::Direct(n) | Stall::Thread(n) => n,
            Stall::Parent(_) => 0,
            Stall::Cold => 2,
        },
    );
    let parent = if let Stall::Parent(n) = stall {
        Some(discord_mock::hang_channel_reads(f.channel, n))
    } else {
        None
    };
    let hung = parent.as_ref().unwrap_or(&reads);
    let data = f.gateway_data();
    let event = serenity::FullEvent::Message {
        new_message: new_message.clone(),
    };
    let mut intake = Box::pin(router::handle_event(ctx, &event, &data));
    tokio::select! {
        started = tokio::time::timeout(Duration::from_secs(5), hung.1.entered.notified()) => started.expect("the first channel read actually stalled"),
        r = &mut intake => panic!("admission finished before stalled read: {r:?}"),
    }
    assert_eq!(reads.1.reaction_count(f.message), 0);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::time::resume();
    if matches!(stall, Stall::Cold) {
        tokio::select! {
            started = tokio::time::timeout(Duration::from_secs(5), hung.1.entered.notified()) => started.expect("retry without resend"),
            r = &mut intake => panic!("discarded before recovery: {r:?}"),
        }
        assert_eq!(reads.1.reaction_count(f.message), 0);
        assert!(starts.try_recv().is_err());
        hung.1.release.notify_waiters();
    }
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    tokio::time::timeout_at(end, intake)
        .await
        .expect("admission within the first reaction window")
        .unwrap();
    let posts = f.gateway_posts.written_texts();
    assert!(
        posts.iter().all(|text| !text.starts_with("⛔")),
        "{posts:?}"
    );
    let started = tokio::time::timeout_at(end, starts.recv())
        .await
        .unwrap_or_else(|_| panic!("turn did not start: {posts:?}"));
    assert_eq!(started, Some((channel, f.message, true)));
    assert!(
        reads.1.reaction_count(f.message) > 0,
        "no first reaction at dispatch"
    );
    if matches!(stall, Stall::Cold) {
        new_message.id = serenity::MessageId::new(f.message + 1);
        let foreign = crate::services::discord::Data {
            provider: ProviderKind::Codex,
            ..f.gateway_data()
        };
        let foreign_event = serenity::FullEvent::Message { new_message };
        tokio::time::timeout(
            Duration::from_secs(10),
            Box::pin(router::handle_event(ctx, &foreign_event, &foreign)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(reads.1.reaction_count(f.message + 1), 0);
    }
    drop((parent, reads));
    deliver_gateway(f, &event).await;
    assert!(starts.try_recv().is_err(), "redelivery or foreign dispatch");
    assert!(
        f.gateway_posts
            .written_texts()
            .iter()
            .all(|text| !text.starts_with("⛔"))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn registered_gateway_read_timeout_has_one_intake_budget_pg() {
    const CASE: &str =
        "boot_input_gateway_tests::registered_gateway_read_timeout_has_one_intake_budget_pg";
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::registered_gateway_read_timeout_has_one_intake_budget_pg"
    )) {
        return;
    }
    for (channel, stall) in [
        (73_369_883, Stall::Direct(1)),
        (73_369_887, Stall::Direct(usize::MAX)),
    ] {
        scenario(CASE, channel, "mac-a", |f| Box::pin(check_stall(f, stall))).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn cold_thread_waits_before_intake_then_recovers_once_pg() {
    scenario(
        "boot_input_gateway_tests::cold_thread_waits_before_intake_then_recovers_once_pg",
        73_369_884,
        "mac-a",
        |f| Box::pin(check_stall(f, Stall::Cold)),
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn known_thread_input_runs_once_after_a_channel_read_hangs_pg() {
    const CASE: &str =
        "boot_input_gateway_tests::known_thread_input_runs_once_after_a_channel_read_hangs_pg";
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::known_thread_input_runs_once_after_a_channel_read_hangs_pg"
    )) {
        return;
    }
    for (channel, stall) in [
        (73_369_885, Stall::Thread(usize::MAX)),
        (73_369_886, Stall::Parent(usize::MAX)),
        (73_369_888, Stall::Parent(1)),
    ] {
        scenario(CASE, channel, "mac-a", |f| Box::pin(check_stall(f, stall))).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn cold_thread_recovery_preserves_gateway_order_pg() {
    scenario(
        "boot_input_gateway_tests::cold_thread_recovery_preserves_gateway_order_pg",
        73_369_889,
        "mac-a",
        |f| {
            Box::pin(async move {
                let _host = ready_gateway(f).await;
                let thread = ready_thread_writer(f).await;
                let serenity::FullEvent::Message { mut new_message } = gateway_message(f) else {
                    unreachable!()
                };
                new_message.channel_id = thread;
                let first = serenity::FullEvent::Message {
                    new_message: new_message.clone(),
                };
                new_message.id = serenity::MessageId::new(f.message + 1);
                new_message.content = "second".into();
                let second = serenity::FullEvent::Message { new_message };
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let _effect = boot_probe::override_boot_effect_for_tests(move |request| {
                    tx.send(request.user_msg_id.get()).unwrap();
                    Ok(crate::services::cluster::intake_turn::IntakeExecution::Executed)
                });
                let hung = discord_mock::hang_channel_reads(thread.get(), 1);
                let mut a = Box::pin(deliver_gateway(f, &first));
                tokio::select! {
                    _ = hung.1.entered.notified() => (),
                    () = &mut a => panic!("first message did not stall"),
                }
                let mut b = Box::pin(deliver_gateway(f, &second));
                tokio::select! {
                    () = &mut b => panic!("later message overtook stalled original"),
                    _ = tokio::time::sleep(Duration::from_millis(250)) => (),
                }
                hung.1.release.notify_waiters();
                tokio::join!(a, b);
                for expected in [f.message, f.message + 1] {
                    let ran = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
                    assert_eq!(ran, Ok(Some(expected)));
                }
                assert!(rx.try_recv().is_err());
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn stopping_writer_refuses_gateway_input_without_custody_pg() {
    scenario(
        "boot_input_gateway_tests::stopping_writer_refuses_gateway_input_without_custody_pg",
        73_369_880,
        "mac-a",
        |f| {
            Box::pin(async move {
                let (publish, home) = resumed_unpublished_home(f).await;
                let stopped = f.handles.pop().unwrap().stop_and_join();
                let event = gateway_message(f);
                assert_route_reason(
                    f.message,
                    "writer_blocked",
                    "writer_stopped",
                    deliver_gateway(f, &event),
                )
                .await;
                assert!(f.disk().is_empty());
                assert!(
                    f.gateway_posts
                        .written_texts()
                        .iter()
                        .any(|text| text.starts_with("⛔"))
                );
                drop(home);
                publish.send(()).unwrap();
                stopped.await.unwrap();
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn ready_writer_keeps_first_input_until_worker_placement_ready_pg() {
    use crate::config::Config;
    use crate::services::cluster::{
        intake_worker::{IntakeTurnPort, TickOutcome, run_intake_worker_tick},
        node_registry, readiness,
    };
    use crate::services::discord::{queue_io::input_owner::ingress, runtime_store};
    use crate::test_support::wait::{WAIT_CAP, poll_within};

    scenario(
        "boot_input_gateway_tests::ready_writer_keeps_first_input_until_worker_placement_ready_pg",
        73_369_578,
        "mac-a",
        |f| {
            Box::pin(async move {
                prepare_gateway(f).await;
                let _env = super::enforce_intake_routing_on("mac-a");
                let _probe = readiness::ScopedExecutionProbe::install(&[("claude", true)]);
                let pool = f.shared.pg_pool.as_ref().unwrap();
                let mut config = Config::default();
                config.cluster.instance_id = Some("mac-a".into());
                node_registry::register_intake_worker_provider("claude");
                node_registry::register_boot_for_tests(pool, &config, config.cluster.role)
                    .await
                    .unwrap();
                assert_eq!(
                    sqlx::query(
                        "UPDATE agents SET discord_channel_id=$1, default_execution_node_id='mac-a'
                         WHERE id='custody-agent'",
                    )
                    .bind(f.channel.to_string())
                    .execute(pool)
                    .await
                    .unwrap()
                    .rows_affected(),
                    1,
                );

                assert_eq!(
                    sqlx::query(
                        "UPDATE intake_outbox SET status='done', completed_at=NOW()
                         WHERE channel_id=$1 AND routing_state='admitted'",
                    )
                    .bind(f.channel.to_string())
                    .execute(pool)
                    .await
                    .unwrap()
                    .rows_affected(),
                    1,
                );

                f.release.add_permits(1);
                poll_within(
                    async || {
                        host::channel_accepts(f.channel)
                            .then_some(())
                            .ok_or_else(|| "writer still starting".into())
                    },
                    WAIT_CAP,
                    "writer hosts the channel before the first placement",
                )
                .await
                .unwrap();
                assert_eq!(
                    for_input_placement("claude", f.channel).await,
                    IntakeRoute::Gateway
                );

                let _generation =
                    runtime_store::allocate_and_publish_process_generation_for_tests(true);
                let channel = serenity::ChannelId::new(f.channel);
                assert_eq!(
                    ingress::adopt(&f.shared, &ProviderKind::Claude, channel).await,
                    Ok(true),
                );

                let expected = f.request();
                let effects = f.effects.clone();
                let _effect = boot_probe::override_boot_effect_for_tests(move |request| {
                    assert_eq!(request.user_msg_id, expected.user_msg_id);
                    assert_eq!(request.user_text, expected.user_text);
                    effects.fetch_add(1, Ordering::SeqCst);
                    Ok(crate::services::cluster::intake_turn::IntakeExecution::Executed)
                });
                let url = "https://boot-placement.invalid/first-input.txt";
                crate::services::discord::router::message_handler::TEST_DOWNLOADS
                    .with(|served| served.borrow_mut().insert(url.into(), b"first".to_vec()));
                let mut event = gateway_message(f);
                if let serenity::FullEvent::Message { new_message } = &mut event {
                    new_message.attachments.push(
                        serde_json::from_value(serde_json::json!({
                            "id": "940632600000061", "filename": "first-input.txt",
                            "size": 5, "url": url, "proxy_url": url
                        }))
                        .unwrap(),
                    );
                }
                let depth = async || {
                    crate::services::discord::mailbox_snapshot(&f.shared, channel)
                        .await
                        .queue_depth()
                };
                deliver_gateway(f, &event).await;
                assert_eq!(depth().await, 1);
                assert!(
                    f.gateway_posts
                        .written_texts()
                        .iter()
                        .all(|text| !text.starts_with("⛔"))
                );

                assert_eq!(
                    run_intake_worker_tick(
                        pool,
                        &f.shared,
                        "mac-a",
                        "claude",
                        "boot-placement-worker",
                        &|| false,
                        IntakeTurnPort {
                            execute: |_, _, _, _, _| panic!("an empty intake poll cannot execute"),
                            resolve_runtime: |_, _| panic!("an empty intake poll has no runtime"),
                        },
                    )
                    .await
                    .unwrap(),
                    TickOutcome::QueueEmpty,
                );
                poll_within(
                    async || {
                        (f.effects.load(Ordering::SeqCst) == 1 && depth().await == 0)
                            .then_some(())
                            .ok_or_else(|| {
                                "waiting for the original to drain after the first poll".into()
                            })
                    },
                    WAIT_CAP,
                    "current-boot readiness releases the original without a heartbeat",
                )
                .await
                .unwrap();
                deliver_gateway(f, &event).await;
                assert_eq!(f.checkpoint(), Some(f.message));
                assert_eq!(f.effects.load(Ordering::SeqCst), 1);
                assert_eq!(depth().await, 0);
            })
        },
    )
    .await;
}

async fn ready_for_placement(f: &Fixture) {
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let channel = f.channel.to_string();
    let settled = sqlx::query(
        "UPDATE intake_outbox SET status='done', completed_at=NOW()
         WHERE channel_id=$1 AND routing_state='admitted'",
    )
    .bind(&channel)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(settled.rows_affected(), 1);
    f.release.add_permits(1);
    crate::test_support::wait::poll_within(
        async || {
            host::channel_accepts(f.channel)
                .then_some(())
                .ok_or_else(|| "writer still starting".into())
        },
        Duration::from_secs(5),
        "the gateway writer is ready while placement points elsewhere",
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn unavailable_configured_node_posts_refusal_on_first_gateway_input_pg() {
    use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
    scenario(
        "boot_input_gateway_tests::unavailable_configured_node_posts_refusal_on_first_gateway_input_pg",
        73_369_582,
        "mac-a",
        |f| Box::pin(async move {
            prepare_gateway(f).await;
            let _env = super::enforce_intake_routing_on("mac-a");
            let pool = f.shared.pg_pool.as_ref().unwrap();
            let identity = OwnerIdentity::new("claude", &f.channel.to_string());
            crate::db::channel_home_preferences::write(
                pool, &identity, 0, uuid::Uuid::new_v4(), Some("missing-worker"),
            ).await.unwrap();
            ready_for_placement(f).await;
            deliver_gateway(f, &gateway_message(f)).await;
            let posts = f.gateway_posts.written_texts();
            assert!(posts.iter().any(|text| text.starts_with("⛔") && text.contains("missing-worker")), "{posts:?}");
            assert_eq!(f.effects.load(Ordering::SeqCst), 0);
        }),
    ).await;
}

#[tokio::test(flavor = "current_thread")]
async fn input_placed_off_the_gateway_waits_and_runs_once_when_it_returns_pg() {
    scenario(
        "boot_input_gateway_tests::input_placed_off_the_gateway_waits_and_runs_once_when_it_returns_pg",
        73_369_581,
        "mac-a",
        |f| {
            Box::pin(async move {
                prepare_gateway(f).await;
                let _env = super::enforce_intake_routing_on("mac-a");
                let pool = f.shared.pg_pool.as_ref().unwrap();
                let channel = f.channel.to_string();
                sqlx::query(
                    "INSERT INTO worker_nodes (instance_id, status, role, effective_role,
                     labels, capabilities, last_heartbeat_at, started_at, updated_at)
                     VALUES ('mac-b', 'online', 'worker', 'worker', '[]', $1, NOW(), NOW(), NOW())",
                )
                .bind(json!({"intake_worker": {"enabled": true, "providers": ["claude"],
                    "features": ["preserve_on_cancel_v1"]}}))
                .execute(pool).await.unwrap();
                sqlx::query(
                    "INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat)
                     VALUES ('claude:mac-b:restart', 'claude', $1, 'mac-b', 'idle', NOW())",
                )
                .bind(&channel).execute(pool).await.unwrap();
                ready_for_placement(f).await;
                let event = gateway_message(f);
                deliver_gateway(f, &event).await;
                let posts = f.gateway_posts.written_texts();
                assert!(
                    posts.iter().all(|text| !text.starts_with("⛔") && !text.contains("다시 보내")),
                    "a brief node mismatch must not ask for a resend: {posts:?}"
                );
                assert_one_custody(f);

                sqlx::query("DELETE FROM sessions WHERE session_key='claude:mac-b:restart'")
                    .execute(pool).await.unwrap();
                release_and_assert_one_effect(f).await;
                deliver_gateway(f, &event).await;
                assert_eq!(f.effects.load(Ordering::SeqCst), 1);
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn deferred_writer_needs_local_custody_at_commit_pg() {
    const CASE: &str = "boot_input_gateway_tests::deferred_writer_needs_local_custody_at_commit_pg";
    if !cutover::test_override::isolated_binding_case(&format!(
        "{}::{CASE}",
        module_path!().rsplit_once("::").unwrap().0,
    )) {
        return;
    }
    for (channel, owner, registered_skill) in [
        (73_369_571, Some("mac-b"), None),
        (73_369_572, None, None),
        (73_369_573, Some("mac-a"), None),
        (73_369_574, Some("mac-b"), Some(true)),
        (73_369_575, None, Some(false)),
        (73_369_576, Some("mac-a"), Some(true)),
    ] {
        scenario(CASE, channel, "mac-a", move |f| {
            Box::pin(async move {
                prepare_gateway(f).await;
                if let Some(registered) = registered_skill {
                    return check_skill_custody(f, owner, registered).await;
                }
                let before = f.checkpoint();
                let event = gateway_message(f);
                during_preflight(change_owner(f, owner), deliver_gateway(f, &event)).await;
                if owner == Some("mac-a") {
                    assert_one_custody(f);
                    release_and_assert_one_effect(f).await;
                } else {
                    assert_eq!(f.checkpoint(), before);
                    assert!(f.gateway_posts.written_texts().is_empty());
                    assert_no_custody(f).await;
                }
            })
        })
        .await;
    }
}

async fn assert_pending_without_effect(f: &Fixture) {
    use crate::services::turn_orchestrator::queued_head::v2_types::InputLocation;
    let mailbox = f.shared.mailbox(serenity::ChannelId::new(f.channel));
    assert!(
        matches!(
            mailbox.v2_input_location(f.message).await,
            Ok(InputLocation::Queued | InputLocation::Held)
        ),
        "writer wake retains the original in custody"
    );
    assert_eq!(f.effects.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn boot_input_recovery_clears_writer_starting_notice_pg() {
    use crate::services::cluster::intake_router_hook::TransientIntake;
    use crate::services::turn_orchestrator::pending_queue_file_path;
    use crate::test_support::wait::poll_within;

    const CASE: &str =
        "boot_input_gateway_tests::boot_input_recovery_clears_writer_starting_notice_pg";
    const HELD: &str = "세션을 준비하는 중이에요. 준비되면 이 글을 바로 처리할게요.";
    if !cutover::test_override::isolated_binding_case(&format!(
        "{}::{CASE}",
        module_path!().rsplit_once("::").unwrap().0,
    )) {
        return;
    }
    for (channel, elapsed, posts, forbidden) in [
        (73_369_555, 5, 0, false),
        (73_369_556, 31, 1, false),
        (73_369_558, 31, 1, true),
    ] {
        scenario(CASE, channel, "mac-a", move |f| {
            Box::pin(async move {
                prepare_gateway(f).await;
                assert_eq!(
                    cutover::intake_route::classify_input_placement("claude", f.channel).await,
                    Err(TransientIntake::WriterStarting),
                );
                let event = gateway_message(f);
                assert_route_reason(
                    f.message,
                    "transient",
                    "WriterStarting",
                    deliver_gateway(f, &event),
                )
                .await;
                assert_one_custody(f);
                let journal = pending_queue_file_path(
                    &ProviderKind::Claude,
                    &f.shared.token_hash,
                    serenity::ChannelId::new(channel),
                )
                .unwrap()
                .with_extension("custody-notices")
                .join(format!("{}.json", f.message));
                poll_within(
                    async || {
                        journal
                            .exists()
                            .then_some(())
                            .ok_or_else(|| "watch has not started".into())
                    },
                    Duration::from_secs(5),
                    "the real custody watch records its start",
                )
                .await
                .unwrap();
                assert_eq!(f.gateway_posts.post_count(channel, HELD), 0);
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(elapsed)).await;
                tokio::time::resume();
                if posts == 1 {
                    poll_within(
                        async || {
                            (f.gateway_posts.visible_delivery_count(HELD) == 1)
                                .then_some(())
                                .ok_or_else(|| "no custody notice arrived".into())
                        },
                        Duration::from_secs(5),
                        "an input still held past the deadline gets a notice",
                    )
                    .await
                    .unwrap();
                    deliver_gateway(f, &event).await;
                    assert_one_custody(f);
                }
                if forbidden {
                    f.gateway_posts.forbid_deletes();
                }
                release_and_assert_one_effect(f).await;
                poll_within(
                    async || {
                        (if forbidden {
                            std::fs::read_to_string(&journal)
                                .ok()
                                .and_then(|record| serde_json::from_str::<Value>(&record).ok())
                                .is_some_and(|record| record["delivery"] == "DeleteUnavailable")
                        } else {
                            f.gateway_posts.visible_delivery_count(HELD) == 0
                        })
                        .then_some(())
                        .ok_or_else(|| "custody notice still visible after delivery".into())
                    },
                    Duration::from_secs(6),
                    "delivered input leaves no custody notice",
                )
                .await
                .unwrap();
                if forbidden {
                    assert_eq!(f.gateway_posts.delete_refusals(), 1);
                }
                deliver_gateway(f, &event).await;
                assert_eq!(f.gateway_posts.post_count(channel, HELD), posts);
                assert_eq!(f.effects.load(Ordering::SeqCst), 1);
            })
        })
        .await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn boot_input_recovery_keeps_writer_after_lease_socket_eof_pg() {
    use crate::services::discord::runtime_bootstrap::gateway_lease::{
        run_bot_spawn_gateway_lease_keepalive, try_acquire_discord_gateway_lease,
    };
    use crate::services::discord::runtime_bootstrap::{
        GatewayHandbackBreaker, request_gateway_release,
    };
    use crate::services::discord::shared_state::gateway_lease_diagnostics::LeaseResult;
    use crate::test_support::wait::{await_within, poll_within};

    scenario(
        "boot_input_gateway_tests::boot_input_recovery_keeps_writer_after_lease_socket_eof_pg",
        73_369_557, "mac-a", |f| {
            Box::pin(async move {
                prepare_gateway(f).await;
                f.release.add_permits(1);
                poll_within(async || {
                    host::channel_accepts(f.channel).then_some(()).ok_or_else(|| "writer starting".into())
                }, Duration::from_secs(5), "writer starts before the transport fails").await.unwrap();
                let generation = f.handles[0].generation();
                let ready = f.shared.restart.current_generation;
                let pool = f.shared.pg_pool.as_ref().unwrap();
                let options = pool.connect_options();
                let upstream = (options.get_host().to_owned(), options.get_port());
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let proxy_options = (*options).clone().host("127.0.0.1")
                    .port(listener.local_addr().unwrap().port()).ssl_mode(sqlx::postgres::PgSslMode::Disable);
                let (disconnect, cut) = tokio::sync::oneshot::channel();
                let proxy = tokio::spawn(async move {
                    let (mut client, _) = listener.accept().await.unwrap();
                    let mut pg = tokio::net::TcpStream::connect((upstream.0.as_str(), upstream.1)).await.unwrap();
                    tokio::select! {
                        _ = cut => {},
                        result = tokio::io::copy_bidirectional(&mut client, &mut pg) => panic!("lease socket closed before the fault: {result:?}"),
                    }
                    drop(client);
                    std::future::pending::<()>().await;
                    drop(pg);
                });
                let proxy_pool = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(proxy_options);
                let provider = ProviderKind::Claude;
                let token_hash = &f.shared.token_hash;
                let lease = try_acquire_discord_gateway_lease(&proxy_pool, token_hash, &provider).await.unwrap().unwrap();
                let pid = lease.session().pid;
                let diagnostics = &f.shared.restart.gateway_lease_diagnostics;
                let (rest, gateway, server) = discord_mock::start(f.gateway_posts.clone()).await;
                let http = serenity::HttpBuilder::new("test-token").proxy(rest).ratelimiter_disabled(true).build();
                let client = serenity::ClientBuilder::new_with_http(http, serenity::GatewayIntents::DIRECT_MESSAGES).await.unwrap();
                *client.ws_url.lock().await = gateway;
                let task = run_bot_spawn_gateway_lease_keepalive(
                    lease, &f.shared, &provider, token_hash.clone(), client.shard_manager.clone(),
                    GatewayHandbackBreaker::for_owner(provider.as_str(), token_hash),
                ).expect("live gateway");
                tokio::task::yield_now().await;
                disconnect.send(()).unwrap();
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(15)).await;
                tokio::time::resume();
                poll_within(async || {
                    (diagnostics.projection().last_result == Some(LeaseResult::Held))
                        .then_some(()).ok_or_else(|| "the disconnected backend still holds the lease".into())
                }, Duration::from_secs(6), "real PostgreSQL refuses the first reacquire").await.unwrap();
                let _ = await_within(request_gateway_release(&provider), Duration::from_secs(6)).await;
                let root = crate::config::runtime_root().unwrap();
                proxy.abort();
                let _ = await_within(proxy, Duration::from_secs(5)).await;
                assert!(!root.join("restart_pending").exists(), "an old session from this process cannot request a process restart");
                poll_within(async || {
                    let still_live: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1)")
                        .bind(pid).fetch_one(pool).await.unwrap();
                    (!still_live).then_some(()).ok_or_else(|| "old PG socket still draining".into())
                }, Duration::from_secs(5), "the downstream close reaches PostgreSQL").await.unwrap();
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(15)).await;
                tokio::time::resume();
                poll_within(async || {
                    diagnostics.projection().holder.and_then(|holder| holder.pid).filter(|new| *new != pid)
                        .filter(|_| host::channel_accepts(f.channel))
                        .ok_or_else(|| "fresh same-process lease and original writer not ready".into())
                }, Duration::from_secs(6), "the same runtime recovers the lease in place").await.unwrap();
                assert!(!root.join("restart_pending").exists());
                assert!(!task.join.is_finished());
                assert!(f.handles[0].live());
                assert_eq!(f.handles[0].generation(), generation);
                assert_eq!(f.shared.restart.current_generation, ready);
                task.join.abort();
                let _ = await_within(task.join, Duration::from_secs(5)).await;
                server.abort();
            })
        },
    ).await;
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_native_gateway_redelivery_starts_one_original_after_ready_pg() {
    const CASE: &str = "boot_input_gateway_tests::writer_boot_native_gateway_redelivery_starts_one_original_after_ready_pg";
    const HELD: &str = "잠시 연결이 불안정해 입력을 보관했어요. 연결이 돌아오면 이어서 처리할게요.";
    if !cutover::test_override::isolated_binding_case(&format!(
        "{}::{CASE}",
        module_path!().rsplit_once("::").unwrap().0
    )) {
        return;
    }
    for (channel, elapsed, notices) in [(73_369_541, 5, 0), (73_369_542, 31, 1)] {
        scenario(CASE, channel, "mac-a", move |f| {
            Box::pin(async move {
                prepare_gateway(f).await;
                f.live(ProviderKind::Codex).await.unwrap();
                f.assert_refused();
                assert!(f.disk().is_empty());
                f.global.uncertain_for_test();
                let event = gateway_message(f);
                for _ in 0..2 {
                    deliver_gateway(f, &event).await;
                    let posts = f.gateway_posts.written_texts();
                    assert_eq!(
                        (
                            posts.iter().any(|text| text.starts_with("⛔")),
                            f.disk().len()
                        ),
                        (false, 1),
                        "Unknown lease must retain exactly one original without a blocked notice"
                    );
                    assert_one_custody(f);
                }
                assert!(
                    f.shared
                        .dispatch
                        .intake_dedup
                        .contains_key(&format!("mid:{}", f.message))
                );
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(elapsed)).await;
                tokio::time::resume();
                if notices > 0 {
                    crate::test_support::wait::poll_within(
                        async || {
                            (f.gateway_posts.post_count(f.channel, HELD) == 1)
                                .then_some(())
                                .ok_or_else(|| "custody notice has not arrived".into())
                        },
                        Duration::from_secs(5),
                        "Discord custody notice",
                    )
                    .await
                    .unwrap();
                    assert_pending_without_effect(f).await;
                    deliver_gateway(f, &event).await;
                } else {
                    f.release.add_permits(1);
                    crate::test_support::wait::poll_within(
                        async || {
                            host::channel_accepts(f.channel)
                                .then_some(())
                                .ok_or_else(|| "writer has not published readiness".into())
                        },
                        Duration::from_secs(5),
                        "writer readiness while the gateway lease is unknown",
                    )
                    .await
                    .unwrap();
                    assert_pending_without_effect(f).await;
                }
                f.global.reacquired().unwrap();
                release_and_assert_one_effect(f).await;
                deliver_gateway(f, &event).await;
                assert_eq!(f.gateway_posts.post_count(f.channel, HELD), notices);
                assert!(
                    f.gateway_posts
                        .written_texts()
                        .iter()
                        .all(|text| !text.starts_with("⛔"))
                );
                assert_eq!(f.effects.load(Ordering::SeqCst), 1);
                assert!(f.disk().is_empty());
            })
        })
        .await;
    }
    scenario(CASE, 73_369_543, "mac-b", |f| {
        Box::pin(async move {
            f.live(ProviderKind::Claude).await.unwrap();
            f.assert_refused();
            assert!(f.disk().is_empty());
        })
    })
    .await;
}

async fn stop_fixture_writer(f: &mut Fixture) {
    f.release.add_permits(1);
    for handle in f.handles.drain(..) {
        crate::test_support::wait::await_within(handle.stop_and_join(), Duration::from_secs(5))
            .await
            .unwrap();
    }
    assert!(!host::process_readiness().is_hosted(f.channel));
}

async fn assert_startup_custody(f: &mut Fixture, initial_read_timeout: bool) {
    stop_fixture_writer(f).await;
    let snapshot = cutover::boot_snapshot().unwrap();
    snapshot.install_execution(f.channel, None);
    let boot = snapshot.adopted(crate::services::tui_o::channel_policy::Adoption::Committed);
    let _boot = cutover::test_override::force_boot(boot);
    let snapshot = cutover::boot_snapshot().unwrap();
    if initial_read_timeout {
        snapshot.install_execution_observation(
            f.channel,
            Err(execution::ReadError::temporary(
                "execution owner PG read timed out",
            )),
        );
    }
    prepare_gateway(f).await;
    let event = gateway_message(f);
    deliver_gateway(f, &event).await;
    let blocked = f
        .gateway_posts
        .written_texts()
        .iter()
        .any(|text| text.starts_with("⛔"));
    assert_eq!(
        (blocked, f.disk().len()),
        (false, 1),
        "startup input must reach custody without a blocked notice"
    );
    assert_one_custody(f);

    let observed = execution::read_observation(
        f.shared.pg_pool.as_ref().unwrap(),
        "claude",
        f.channel,
        "mac-a",
    )
    .await;
    assert!(matches!(observed, Ok(Some(_))));
    snapshot.install_execution_observation(f.channel, observed);
    let parts = parts_with_rest(
        &f.shared,
        &ProviderKind::Claude,
        None,
        Some(f.discord.http.clone()),
    );
    f.handles = host::start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        || parts,
    );
    assert_eq!(f.handles.len(), 1);
    release_and_assert_one_effect(f).await;
    deliver_gateway(f, &event).await;
    assert_eq!(f.effects.load(Ordering::SeqCst), 1);
    assert!(
        f.gateway_posts
            .written_texts()
            .iter()
            .all(|text| !text.starts_with("⛔"))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_startup_custody_before_writer_registration_pg() {
    const CASE: &str =
        "boot_input_gateway_tests::writer_boot_startup_custody_before_writer_registration_pg";
    if !cutover::test_override::isolated_binding_case(&format!(
        "{}::{CASE}",
        module_path!().rsplit_once("::").unwrap().0,
    )) {
        return;
    }
    for (channel, initial_read_timeout) in [(73_369_544, false), (73_369_548, true)] {
        scenario(CASE, channel, "mac-a", move |f| {
            Box::pin(assert_startup_custody(f, initial_read_timeout))
        })
        .await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_startup_custody_after_owner_read_timeout_pg() {
    scenario(
        "boot_input_gateway_tests::writer_boot_startup_custody_after_owner_read_timeout_pg",
        73_369_545,
        "mac-a",
        |f| {
            Box::pin(async move {
                use crate::services::discord::runtime_bootstrap::{owner_cleanup, owner_execution};
                prepare_gateway(f).await;
                let provider = ProviderKind::Claude;
                let pool = f.shared.pg_pool.as_ref().unwrap();
                let timed = sqlx::postgres::PgPoolOptions::new()
                    .max_connections(1)
                    .connect_with(
                        (*pool.connect_options())
                            .clone()
                            .options([("statement_timeout", "150ms")]),
                    )
                    .await
                    .unwrap();
                let mut lock = pool.begin().await.unwrap();
                sqlx::query("LOCK TABLE intake_session_owners IN ACCESS EXCLUSIVE MODE")
                    .execute(&mut *lock)
                    .await
                    .unwrap();
                owner_execution::refresh(&provider, Some(&timed)).await;
                lock.rollback().await.unwrap();
                let view = cutover::boot_snapshot()
                    .unwrap()
                    .execution(f.channel)
                    .unwrap();
                assert!(
                    view.permit.unwrap_err().contains("statement timeout"),
                    "Postgres returned its own timeout before the outer deadline"
                );
                deliver_gateway(f, &gateway_message(f)).await;
                let blocked = f
                    .gateway_posts
                    .written_texts()
                    .iter()
                    .any(|text| text.starts_with("⛔"));
                assert_eq!(
                    (blocked, f.disk().len()),
                    (false, 1),
                    "statement timeout must preserve custody"
                );
                assert_one_custody(f);

                owner_cleanup::refresh_writers(&f.shared, &provider, None).await;
                release_and_assert_one_effect(f).await;
                timed.close().await;
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_startup_custody_refuses_damaged_store_pg() {
    const CASE: &str =
        "boot_input_gateway_tests::writer_boot_startup_custody_refuses_damaged_store_pg";
    if !cutover::test_override::isolated_binding_case(&format!(
        "{}::{CASE}",
        module_path!().rsplit_once("::").unwrap().0,
    )) {
        return;
    }
    for (channel, after_activation) in [(73_369_547, false), (73_369_550, true)] {
        scenario(CASE, channel, "mac-a", move |f| {
            Box::pin(async move {
                use crate::services::tui_o::{
                    channel_policy::Adoption,
                    store::{ERA_FILE, STORE_DIR_NAME},
                };
                prepare_gateway(f).await;
                stop_fixture_writer(f).await;
                let snapshot = cutover::boot_snapshot().unwrap();
                let _boot =
                    cutover::test_override::force_boot(snapshot.adopted(Adoption::Committed));
                let root = crate::config::runtime_root().unwrap();
                let store = root.join(STORE_DIR_NAME);
                if after_activation {
                    use crate::services::tui_o::writer::activation::test_hook::{self, Step};
                    std::fs::remove_dir_all(&store).unwrap();
                    cutover::boot_snapshot()
                        .unwrap()
                        .install_execution(f.channel, None);
                    crate::services::discord::runtime_bootstrap::owner_execution::prepare(
                        &ProviderKind::Claude,
                        f.shared.pg_pool.as_ref(),
                    )
                    .await;
                    test_hook::set(f.channel, Step::AfterWrite, move || {
                        std::fs::remove_file(store.join(ERA_FILE))
                            .map_err(|error| error.to_string())
                    });
                } else {
                    std::fs::remove_file(store.join(ERA_FILE)).unwrap();
                }
                let event = gateway_message(f);
                let channel = serenity::ChannelId::new(f.channel);
                use crate::services::discord::{queue_io::input_owner::ingress, runtime_store};
                let _generation =
                    runtime_store::allocate_and_publish_process_generation_for_tests(true);
                async {
                    assert_eq!(
                        ingress::adopt(&f.shared, &ProviderKind::Claude, channel).await,
                        Ok(true),
                    );
                    deliver_gateway(f, &event).await;
                }
                .await;
                let before = crate::services::discord::mailbox_snapshot(&f.shared, channel).await;
                assert!(before.v2_queue.is_some());
                assert_eq!(before.queue_depth(), 1);
                assert!(
                    f.gateway_posts
                        .written_texts()
                        .iter()
                        .all(|text| !text.starts_with("⛔"))
                );
                let posted = {
                    use crate::services::turn_orchestrator::pending_queue_file_path;
                    let input = serenity::MessageId::new(f.message);
                    if let Some(watch) =
                        router::abort_transient_watch_for_test(&f.shared, channel, input)
                    {
                        crate::test_support::wait::poll_within(
                            async || {
                                watch
                                    .is_finished()
                                    .then_some(())
                                    .ok_or_else(|| "old watch is running".into())
                            },
                            Duration::from_secs(5),
                            "stop the former runtime's watch",
                        )
                        .await
                        .unwrap();
                    }
                    let path = pending_queue_file_path(
                        &ProviderKind::Claude,
                        &f.shared.token_hash,
                        channel,
                    )
                    .unwrap()
                    .with_extension("custody-notices")
                    .join(format!("{input}.json"));
                    let posted = f.message + 100;
                    f.gateway_posts
                        .seed_message(posted, "custody notice from prior process");
                    let lock = runtime_store::record_lock::lock_record_path(&path).unwrap();
                    std::fs::write(
                        path,
                        json!({"first_held_ms":0,"delivery":{"Posted":posted}}).to_string(),
                    )
                    .unwrap();
                    drop(lock);
                    posted
                };
                let parts = parts_with_rest(
                    &f.shared,
                    &ProviderKind::Claude,
                    None,
                    Some(f.discord.http.clone()),
                );
                let mut handles = host::start_managed(
                    ShadowProvider::Claude,
                    true,
                    cutover::boot_ownership(),
                    || parts,
                );
                assert_eq!(handles.len(), 1);
                crate::test_support::wait::poll_within(
                    async || {
                        host::channel_startup_failure(f.channel)
                            .map(|_| ())
                            .ok_or_else(|| "writer has not recorded the startup failure".into())
                    },
                    Duration::from_secs(5),
                    "permanent store recovery refusal",
                )
                .await
                .unwrap();
                assert!(host::process_readiness().is_hosted(f.channel));
                crate::test_support::wait::await_within(
                    handles.pop().unwrap().stop_and_join(),
                    Duration::from_secs(5),
                )
                .await
                .unwrap();
                if after_activation {
                    assert_eq!(
                        host::channel_startup_failure(f.channel).as_deref(),
                        Some("no writer era")
                    );
                }
                let held_notice = "⛔ 세션을 준비하지 못해 보관해 둔 글을 처리하지 못했어요.";
                crate::test_support::wait::poll_within(
                    async || {
                        let snapshot =
                            crate::services::discord::mailbox_snapshot(&f.shared, channel).await;
                        if f.gateway_posts.post_count(f.channel, held_notice) == 1
                            && !snapshot.holds_input()
                        {
                            Ok(())
                        } else {
                            Err(format!(
                                "confirmed store damage has not settled: queued={} posts={:?}",
                                snapshot.queue_depth(),
                                f.gateway_posts.written_texts()
                            ))
                        }
                    },
                    Duration::from_secs(7),
                    "held input must be refused and released",
                )
                .await
                .unwrap();
                crate::test_support::wait::poll_within(
                    async || {
                        f.gateway_posts
                            .deleted()
                            .contains(&posted)
                            .then_some(())
                            .ok_or_else(|| "prior custody notice still visible".into())
                    },
                    Duration::from_secs(6),
                    "delete prior custody notice after V2 refusal",
                )
                .await
                .unwrap();
                deliver_gateway(f, &event).await;
                assert_eq!(f.gateway_posts.post_count(f.channel, held_notice), 1);
                f.message += 1;
                deliver_gateway(f, &gateway_message(f)).await;
                assert!(
                    f.gateway_posts.written_texts().iter().any(|text| {
                        text.starts_with("⛔")
                            && text.as_str() != held_notice
                            && !text.contains("/o_store/")
                    }),
                    "new input gets immediate refusal without revealing the store path"
                );
                assert_eq!(f.effects.load(Ordering::SeqCst), 0);
            })
        })
        .await;
    }
}

#[derive(Clone)]
struct HistoryState {
    channel: u64,
    rows: Vec<Value>,
    fetched: Arc<AtomicUsize>,
    returned: Arc<Mutex<Vec<u64>>>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Semaphore>,
    first: Arc<AtomicBool>,
    unhandled: Arc<Mutex<Vec<String>>>,
}

struct HistoryHttp {
    http: Arc<serenity::Http>,
    state: HistoryState,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for HistoryHttp {
    fn drop(&mut self) {
        self.state.release.add_permits(1);
        self.server.abort();
    }
}

fn history_id(row: &Value) -> u64 {
    row["id"].as_str().unwrap().parse().unwrap()
}

async fn history_response(
    axum::extract::State(state): axum::extract::State<HistoryState>,
    request: axum::http::Request<axum::body::Body>,
) -> axum::response::Response {
    if discord_mock::host_port_probe(&request) {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    let path = request.uri().path().to_owned();
    if request.method() == axum::http::Method::GET {
        if path == "/api/v10/users/@me" {
            return axum::Json(json!({"id":"1","username":"fixture","discriminator":"0001",
                "avatar":null,"bot":true}))
            .into_response();
        }
        if path == format!("/api/v10/channels/{}", state.channel) {
            return axum::Json(discord_mock::guild_channel_json(
                state.channel,
                BOOT_GATEWAY,
            ))
            .into_response();
        }
        if let Some(response) = discord_mock::guild_discovery_response(&path) {
            return axum::Json(response).into_response();
        }
        if path == format!("/api/v10/channels/{}/messages", state.channel) {
            state.fetched.fetch_add(1, Ordering::SeqCst);
            if !state.first.swap(true, Ordering::SeqCst) {
                state.entered.notify_one();
                state
                    .release
                    .clone()
                    .acquire_owned()
                    .await
                    .unwrap()
                    .forget();
            }
            let query: std::collections::HashMap<_, _> =
                url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                    .into_owned()
                    .collect();
            let value = |key: &str| query.get(key).map(|value| value.parse::<u64>().unwrap());
            let (before, after) = (value("before"), value("after"));
            assert!(before.is_none() || after.is_none());
            let limit = value("limit").unwrap_or(50) as usize;
            assert!((1..=100).contains(&limit));
            let mut rows = state.rows.clone();
            rows.retain(|row| {
                before.is_none_or(|before| history_id(row) < before)
                    && after.is_none_or(|after| history_id(row) > after)
            });
            rows.sort_by_key(|row| std::cmp::Reverse(history_id(row)));
            if after.is_some() {
                rows.drain(..rows.len().saturating_sub(limit));
            } else {
                rows.truncate(limit);
            }
            state
                .returned
                .lock()
                .unwrap()
                .extend(rows.iter().map(history_id));
            return axum::Json(rows).into_response();
        }
    }
    state
        .unhandled
        .lock()
        .unwrap()
        .push(format!("{} {}", request.method(), request.uri()));
    (
        axum::http::StatusCode::NOT_FOUND,
        axum::Json(json!({"message":"unexpected history fixture endpoint","code":0})),
    )
        .into_response()
}

impl HistoryHttp {
    fn assert_no_unhandled(&self) {
        let requests = self.state.unhandled.lock().unwrap();
        assert!(
            requests.is_empty(),
            "unexpected history fixture requests: {requests:?}"
        );
    }

    async fn start(f: &Fixture) -> Self {
        let mut human =
            discord_mock::history_message_json(f.message, &f.request().user_text, false);
        human["channel_id"] = json!(f.channel.to_string());
        human["author"]["id"] = json!("7");
        let mut anchor = discord_mock::history_message_json(f.message - 1, "previous reply", true);
        anchor["channel_id"] = json!(f.channel.to_string());
        anchor["author"]["id"] = json!("1");
        let state = HistoryState {
            channel: f.channel,
            rows: vec![human, anchor],
            fetched: Arc::new(AtomicUsize::new(0)),
            returned: Arc::new(Mutex::new(Vec::new())),
            entered: Arc::new(tokio::sync::Notify::new()),
            release: Arc::new(tokio::sync::Semaphore::new(0)),
            first: Arc::new(AtomicBool::new(false)),
            unhandled: Arc::new(Mutex::new(Vec::new())),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .fallback(history_response)
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        Self {
            http,
            state,
            server,
        }
    }
}

struct CatchUpTask(tokio::task::JoinHandle<()>);
impl Drop for CatchUpTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn foreign_o_input_recovers_once_after_handback_pg() {
    scenario(
        "boot_input_gateway_tests::foreign_o_input_recovers_once_after_handback_pg",
        73_369_522,
        "mac-a",
        |f| {
            Box::pin(async move {
                use crate::services::discord::{advance_last_message_checkpoint, catch_up};
                use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

                let subscriber = tracing_subscriber::fmt()
                    .with_test_writer()
                    .with_max_level(tracing::Level::INFO)
                    .with_ansi(false)
                    .finish();
                let _trace = tracing::subscriber::set_default(subscriber);
                prepare_gateway(f).await;
                let provider = ProviderKind::Claude;
                let channel = serenity::ChannelId::new(f.channel);
                let checkpoint = f.message - 1;
                advance_last_message_checkpoint(
                    &f.shared,
                    &provider,
                    channel,
                    serenity::MessageId::new(checkpoint),
                );
                let history = HistoryHttp::start(f).await;
                history.state.release.add_permits(1);

                {
                    let _foreign = select(&provider, f.channel, "mac-b", "mac-b");
                    let observed = execution::read_observation(
                        f.shared.pg_pool.as_ref().unwrap(),
                        provider.as_str(),
                        f.channel,
                        "mac-b",
                    )
                    .await;
                    assert!(observed.is_err(), "the PG execution owner is mac-a");
                    cutover::boot_snapshot()
                        .unwrap()
                        .install_execution_observation(f.channel, observed);
                    f.live(provider.clone()).await.unwrap();
                    deliver_gateway(f, &gateway_message(f)).await;
                    await_within(
                        catch_up::catch_up_missed_messages(&history.http, &f.shared, &provider),
                        WAIT_CAP,
                    )
                    .await;
                    assert!(f.discord.posts.lock().unwrap().is_empty());
                    assert_eq!(f.checkpoints.load(Ordering::SeqCst), 0);
                    assert_eq!(f.effects.load(Ordering::SeqCst), 0);
                    assert!(f.disk().is_empty());
                    assert_eq!(
                        f.shared.last_message_ids.get(&channel).map(|id| *id),
                        Some(checkpoint)
                    );
                }

                let expected = f.request();
                let effects = f.effects.clone();
                let _effect = boot_probe::override_boot_effect_for_tests(move |request| {
                    assert_eq!(request.user_msg_id, expected.user_msg_id);
                    assert_eq!(request.user_text, expected.user_text);
                    effects.fetch_add(1, Ordering::SeqCst);
                    Ok(crate::services::cluster::intake_turn::IntakeExecution::Executed)
                });
                f.release.add_permits(1);
                poll_within(
                    async || {
                        host::channel_accepts(f.channel)
                            .then_some(())
                            .ok_or_else(|| "home writer is still starting".into())
                    },
                    WAIT_CAP,
                    "home writer readiness",
                )
                .await
                .unwrap();
                await_within(
                    Box::pin(catch_up::catch_up_missed_messages(
                        &history.http,
                        &f.shared,
                        &provider,
                    )),
                    WAIT_CAP,
                )
                .await;
                assert!(history.state.returned.lock().unwrap().contains(&f.message));
                poll_within(
                    async || {
                        (f.effects.load(Ordering::SeqCst) == 1 && f.disk().is_empty())
                            .then_some(())
                            .ok_or_else(|| "the recovered original has not drained once".into())
                    },
                    WAIT_CAP,
                    "home catch-up execution",
                )
                .await
                .unwrap();
                assert_eq!(
                    f.shared.last_message_ids.get(&channel).map(|id| *id),
                    Some(f.message)
                );
                await_within(
                    catch_up::catch_up_missed_messages(&history.http, &f.shared, &provider),
                    WAIT_CAP,
                )
                .await;
                history.assert_no_unhandled();
                assert!(f.disk().is_empty());
                assert_eq!(f.effects.load(Ordering::SeqCst), 1);
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_native_gateway_and_inflight_catchup_keep_one_original_pg() {
    scenario(
        "boot_input_gateway_tests::writer_boot_native_gateway_and_inflight_catchup_keep_one_original_pg",
        73_369_542, "mac-a", |f| Box::pin(async move {
            prepare_gateway(f).await;
            let history = HistoryHttp::start(f).await;
            crate::services::discord::advance_last_message_checkpoint(
                &f.shared, &ProviderKind::Claude, serenity::ChannelId::new(f.channel),
                serenity::MessageId::new(f.message - 1),
            );
            let (http, shared) = (history.http.clone(), f.shared.clone());
            let mut catchup = CatchUpTask(tokio::spawn(async move {
                crate::services::discord::catch_up::catch_up_missed_messages(
                    &http, &shared, &ProviderKind::Claude,
                ).await;
            }));
            tokio::time::timeout(Duration::from_secs(5), history.state.entered.notified())
                .await.expect("the actual catch-up must request the seeded history");
            let event = gateway_message(f);
            deliver_gateway(f, &event).await;
            assert_one_custody(f);
            history.state.release.add_permits(1);
            tokio::time::timeout(Duration::from_secs(10), &mut catchup.0)
                .await.expect("actual catch-up finishes against durable gateway custody").unwrap();
            assert!(history.state.fetched.load(Ordering::SeqCst) > 0);
            assert!(history.state.returned.lock().unwrap().contains(&f.message),
                "same source ID was returned to catch-up, so zero fetched messages cannot pass");
            history.assert_no_unhandled();
            assert_one_custody(f);
            release_and_assert_one_effect(f).await;
        }),
    ).await;
}

#[tokio::test(flavor = "current_thread")]
async fn ready_v2_writer_retries_locked_channel_home_with_custody_pg() {
    scenario_with(
        "boot_input_gateway_tests::ready_v2_writer_retries_locked_channel_home_with_custody_pg",
        73_369_549,
        "mac-a",
        Some("100ms"),
        true,
        |f| {
            Box::pin(async move {
                use crate::services::discord::{queue_io::input_owner::ingress, runtime_store};
                use crate::test_support::wait::poll_within;

                let notice_after = Duration::from_secs(16);
                router::boot_probe::set_custody_notice_after(
                    serenity::ChannelId::new(f.channel),
                    notice_after,
                );
                prepare_gateway(f).await;
                f.discord.custody_rejections.lock().unwrap().extend([403, 503]);
                let ack = Arc::new(tokio::sync::Semaphore::new(0));
                *f.discord.custody_ack.lock().unwrap() = Some(ack.clone());
                f.release.add_permits(1);
                poll_within(
                    async || {
                        host::channel_accepts(f.channel)
                            .then_some(())
                            .ok_or_else(|| "writer starting".into())
                    },
                    Duration::from_secs(5),
                    "ready writer before the PG fault",
                )
                .await
                .unwrap();

                let _generation =
                    runtime_store::allocate_and_publish_process_generation_for_tests(true);
                let pool = f.shared.pg_pool.as_ref().unwrap();
                let mut lock = pool.begin().await.unwrap();
                sqlx::query("LOCK TABLE channel_home_preferences IN ACCESS EXCLUSIVE MODE")
                    .execute(&mut *lock)
                    .await
                    .unwrap();
                use router::message_handler::{
                    RootRecoveryDriveEvent, install_root_recovery_drive_probe,
                };
                let channel = serenity::ChannelId::new(f.channel);
                let (_probe, handoffs) = install_root_recovery_drive_probe(channel);
                async {
                        assert_eq!(
                            ingress::adopt(&f.shared, &ProviderKind::Claude, channel).await,
                            Ok(true)
                        );
                        crate::test_support::wait::await_within(
                            f.live(ProviderKind::Claude),
                            Duration::from_secs(8),
                        )
                        .await
                        .unwrap();
                    }
                    .await;

                assert_eq!(
                    crate::services::discord::mailbox_snapshot(&f.shared, channel)
                        .await
                        .queue_depth(),
                    1
                );
                assert_eq!(f.checkpoints.load(Ordering::SeqCst), 1);
                let mut observed = 0;
                let mut attempts = || {
                    for event in handoffs.try_iter() {
                        let RootRecoveryDriveEvent::Handoff(message, Err(error)) = event else {
                            panic!("the locked home must hold every owner handoff");
                        };
                        assert_eq!(message, f.message);
                        assert_eq!(error, router::TRANSIENT_HELD);
                        observed += 1;
                    }
                    observed
                };
                poll_within(
                    || {
                        let ready = attempts() >= 4;
                        async move {
                            ready
                                .then_some(())
                                .ok_or_else(|| "waiting for repeated home admission".into())
                        }
                    },
                    Duration::from_secs(9),
                    "retry even while SELECT 1 succeeds",
                )
                .await
                .unwrap();
                let previous = attempts();
                let started = tokio::time::Instant::now();
                poll_within(
                    || {
                        let ready = attempts() >= previous + 2;
                        async move {
                            ready
                                .then_some(())
                                .ok_or_else(|| "waiting for the next retries".into())
                        }
                    },
                    Duration::from_secs(7),
                    "repeated holds recheck on the retry clock",
                )
                .await
                .unwrap();
                assert!(
                    started.elapsed() >= Duration::from_secs(2),
                    "ready writer spins through the locked lookup"
                );

                let notice =
                    "잠시 연결이 불안정해 입력을 보관했어요. 연결이 돌아오면 이어서 처리할게요.";
                let posts = |text: &str| {
                    f.discord
                        .posts
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|body| body["content"].as_str() == Some(text))
                        .count()
                };
                poll_within(
                    async || {
                        (posts(notice) == 1)
                            .then_some(())
                            .ok_or_else(|| "waiting for the custody notice".into())
                    },
                    notice_after + Duration::from_secs(10),
                    "one notice despite a ready writer and a healthy SQL ping",
                )
                .await
                .unwrap();
                assert!(f.discord.custody_rejections.lock().unwrap().is_empty());
                assert!(f.discord.history_reads.load(Ordering::SeqCst) > 0);
                assert_eq!(f.effects.load(Ordering::SeqCst), 0);
                assert!(f.discord.posts.lock().unwrap().iter().all(|body| {
                    body["content"]
                        .as_str()
                        .is_none_or(|text| !text.starts_with("⛔"))
                }));

                poll_within(
                    async || {
                        (!crate::services::discord::queue_io::input_owner::drive::running_for_test(f.channel))
                            .then_some(()).ok_or_else(|| "old owner drive still running".into())
                    },
                    Duration::from_secs(3),
                    "finish the old owner's handoff before replacing its mailbox",
                ).await.unwrap();
                let message = serenity::MessageId::new(f.message);
                let stopped = router::abort_transient_watch_for_test(&f.shared, channel, message)
                    .expect("the first process still monitors the held input");
                poll_within(
                    async || {
                        stopped
                            .is_finished()
                            .then_some(())
                            .ok_or_else(|| "watch still live".into())
                    },
                    Duration::from_secs(3),
                    "discard the first process's custody watch",
                )
                .await
                .unwrap();

                ack.add_permits(1);
                f.shared.mailboxes.remove_fixture_for_test(channel);

                let (_registry, restored) =
                    runtime(pool, ProviderKind::Claude, f.channel, "gateway").await;
                let restart_root = tempfile::tempdir().unwrap();
                #[cfg(unix)]
                crate::services::discord::turn_finalizer::native_prepare::fixtures::activate(
                    &restored,
                    restart_root.path(),
                );
                let restarted_notice_after = Duration::from_secs(4);
                router::boot_probe::set_custody_notice_after(channel, restarted_notice_after);
                assert_eq!(restored.token_hash, f.shared.token_hash);
                *restored.settings.write().await = f.shared.settings.read().await.clone();
                crate::services::discord::host_defer_gate::tests::map_channel(
                    &restored, channel, BOOT_GATEWAY,
                ).await;
                let fresh_posts = discord_mock::DiscordMockState::new();
                fresh_posts.allow_guild_channel(f.channel, BOOT_GATEWAY);
                let mut visible = discord_mock::history_message_json(f.message + 1, notice, true);
                visible["channel_id"] = json!(channel.to_string());
                visible["embeds"] = f.discord.posts.lock().unwrap().iter()
                    .find(|body| body["content"].as_str() == Some(notice)).unwrap()["embeds"].clone();
                fresh_posts.seed_history_message(visible);
                let (proxy, gateway, server) = discord_mock::start(fresh_posts.clone()).await;
                let ctx = discord_mock::serenity_context(proxy, gateway).await;
                assert!(restored.http.cached_serenity_ctx.set(ctx).is_ok());

                let persisted = crate::services::discord::queue_dispatch::persistence_context(
                    &restored,
                    &ProviderKind::Claude,
                    channel,
                );
                assert_eq!(
                    restored
                        .mailbox(channel)
                        .v2_adopt_kept_file(&persisted, channel)
                        .await,
                    Ok(true),
                );
                assert_eq!(
                    crate::services::discord::mailbox_snapshot(&restored, channel)
                        .await
                        .queue_depth(),
                    1
                );
                let before_restore = attempts();
                crate::services::discord::queue_io::schedule_writer_ready_queue_kick(
                    restored.clone(),
                    ProviderKind::Claude,
                    channel,
                );
                poll_within(
                    || {
                        let retried = attempts() > before_restore;
                        async move {
                            retried
                                .then_some(())
                                .ok_or_else(|| "restored admission did not retry".into())
                        }
                    },
                    Duration::from_secs(8),
                    "restore the held input while PostgreSQL is still locked",
                )
                .await
                .unwrap();
                let restarted = tokio::time::Instant::now();
                let resumed = attempts();
                poll_within(
                    || {
                        let retried = attempts() >= resumed + 2;
                        async move {
                            (retried
 && restarted.elapsed() >= restarted_notice_after + Duration::from_secs(2))
                                .then_some(())
                                .ok_or_else(|| "waiting past the restarted notice deadline".into())
                        }
                    },
                    restarted_notice_after + Duration::from_secs(7),
                    "keep retrying past a fresh notice deadline",
                )
                .await
                .unwrap();
                assert_eq!(posts(notice) + fresh_posts.post_count(f.channel, notice), 1);
                assert_eq!(f.effects.load(Ordering::SeqCst), 0);

                lock.rollback().await.unwrap();
                let mut results = Vec::new();
                poll_within(
                    async || {
                        let effects = f.effects.load(Ordering::SeqCst);
                        let depth = crate::services::discord::mailbox_snapshot(&restored, channel)
                            .await
                            .queue_depth();
                        (effects == 1 && depth == 0).then_some(()).ok_or_else(|| {
                            results.extend(handoffs.try_iter().map(
                                |RootRecoveryDriveEvent::Handoff(_, result)| result,
                            ));
                            format!("waiting for the original to drain: effects={effects}, depth={depth}, handoffs={results:?}")
                        })
                    },
                    Duration::from_secs(7),
                    "drain the original after unlocking its lookup",
                )
                .await
                .unwrap();
                assert_eq!(f.effects.load(Ordering::SeqCst), 1);
                assert_eq!(posts(notice) + fresh_posts.post_count(f.channel, notice), 1);
                assert!(fresh_posts.written_texts().iter().all(|text| !text.starts_with("⛔")));
                server.abort();
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn restored_custody_notice_reservation_reconciles_discord_history_pg() {
    const CASE: &str = "boot_input_gateway_tests::restored_custody_notice_reservation_reconciles_discord_history_pg";
    if !cutover::test_override::isolated_binding_case(&format!(
        "{}::{CASE}",
        module_path!().rsplit_once("::").unwrap().0,
    )) {
        return;
    }
    for (channel_id, marked, existing) in [
        (73_369_552, true, false),
        (73_369_553, true, true),
        (73_369_554, false, true),
    ] {
        scenario_with(CASE, channel_id, "mac-a", Some("100ms"), true, move |f| {
            Box::pin(async move {
                use crate::services::discord::{queue_io, runtime_store};
                use crate::services::turn_orchestrator::pending_queue_file_path;
                use crate::test_support::wait::poll_within;
                use router::message_handler::{
                    RootRecoveryDriveEvent, install_root_recovery_drive_probe,
                };

                prepare_gateway(f).await;
                f.release.add_permits(1);
                poll_within(
                    async || {
                        host::channel_accepts(f.channel)
                            .then_some(())
                            .ok_or_else(|| "writer starting".into())
                    },
                    Duration::from_secs(5),
                    "ready writer before the PG fault",
                )
                .await
                .unwrap();

                let _generation =
                    runtime_store::allocate_and_publish_process_generation_for_tests(true);
                let pool = f.shared.pg_pool.as_ref().unwrap();
                let mut lock = pool.begin().await.unwrap();
                sqlx::query("LOCK TABLE channel_home_preferences IN ACCESS EXCLUSIVE MODE")
                    .execute(&mut *lock)
                    .await
                    .unwrap();
                let channel = serenity::ChannelId::new(f.channel);
                let message = serenity::MessageId::new(f.message);
                let (old_probe, old_handoffs) = install_root_recovery_drive_probe(channel);
                async {
                        assert_eq!(
                            queue_io::input_owner::ingress::adopt(
                                &f.shared,
                                &ProviderKind::Claude,
                                channel
                            )
                            .await,
                            Ok(true)
                        );
                        f.live(ProviderKind::Claude).await.unwrap();
                    }
                    .await;
                assert_eq!(f.checkpoints.load(Ordering::SeqCst), 1);
                let mut handed_off = false;
                poll_within(
                    async || {
                        handed_off |= old_handoffs.try_iter().any(|event| {
                            matches!(event, RootRecoveryDriveEvent::Handoff(id, Err(_)) if id == f.message)
                        });
                        (handed_off && !queue_io::input_owner::drive::running_for_test(f.channel))
                            .then_some(())
                            .ok_or_else(|| "old owner drive still live".into())
                    },
                    Duration::from_secs(3),
                    "finish the old owner handoff",
                )
                .await
                .unwrap();
                drop(old_probe);
                let stopped =
                    router::abort_transient_watch_for_test(&f.shared, channel, message).unwrap();
                poll_within(
                    async || {
                        (stopped.is_finished()
                            && !queue_io::input_owner::drive::running_for_test(f.channel))
                        .then_some(())
                        .ok_or_else(|| "old watch or drive still live".into())
                    },
                    Duration::from_secs(3),
                    "stop the original watch and drive",
                )
                .await
                .unwrap();
                f.shared.mailboxes.remove_fixture_for_test(channel);

                let path =
                    pending_queue_file_path(&ProviderKind::Claude, &f.shared.token_hash, channel)
                        .unwrap()
                        .with_extension("custody-notices")
                        .join(format!("{message}.json"));
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let reservation = json!({
                    "first_held_ms": chrono::Utc::now().timestamp_millis() - 31_000,
                    "delivery": if marked { "ReservedMarked" } else { "Reserved" },
                });
                runtime_store::critical_publish(
                    &path,
                    &reservation.to_string(),
                    runtime_store::AtomicWriteContext::new("discord_pending_queue"),
                )
                .unwrap();
                let read_delivery = || {
                    let record: Value =
                        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                    record["delivery"].clone()
                };
                let notice =
                    "잠시 연결이 불안정해 입력을 보관했어요. 연결이 돌아오면 이어서 처리할게요.";
                let visible_id = f.message + 1;
                if existing {
                    let mut visible = discord_mock::history_message_json(visible_id, notice, true);
                    visible["channel_id"] = json!(channel.to_string());
                    if marked {
                        visible["embeds"] = json!([{"footer":{"text":format!("hold-{message}")}}]);
                    }
                    f.gateway_posts.seed_history_message(visible);
                }
                if marked && existing {
                    f.gateway_posts.fail_next_history_read();
                }
                let persistence = crate::services::discord::queue_dispatch::persistence_context(
                    &f.shared,
                    &ProviderKind::Claude,
                    channel,
                );
                assert_eq!(
                    f.shared
                        .mailbox(channel)
                        .v2_adopt_kept_file(&persistence, channel)
                        .await,
                    Ok(true)
                );
                let (_probe, handoffs) = install_root_recovery_drive_probe(channel);
                queue_io::schedule_writer_ready_queue_kick(
                    f.shared.clone(),
                    ProviderKind::Claude,
                    channel,
                );

                if marked && existing {
                    poll_within(
                        async || {
                            (f.gateway_posts.history_reads() > 0)
                                .then_some(())
                                .ok_or_else(|| "first history request not observed".into())
                        },
                        Duration::from_secs(5),
                        "observe the failed history read",
                    )
                    .await
                    .unwrap();
                    assert_eq!(read_delivery(), json!("ReservedMarked"));
                    assert_eq!(f.gateway_posts.post_count(f.channel, notice), 0);
                }
                if marked {
                    poll_within(
                        async || {
                            read_delivery()["Posted"]
                                .as_u64()
                                .filter(|id| *id > 0)
                                .ok_or_else(|| "missing durable Discord receipt".into())
                        },
                        Duration::from_secs(12),
                        "reconcile the reservation into Posted",
                    )
                    .await
                    .map(|id| {
                        if existing {
                            assert_eq!(id, visible_id);
                        }
                    })
                    .unwrap();
                    assert!(f.gateway_posts.history_reads() >= if existing { 2 } else { 1 });
                } else {
                    let mut held = 0;
                    poll_within(
                        async || {
                            held += handoffs
                                .try_iter()
                                .filter(|event| {
                                    matches!(event, RootRecoveryDriveEvent::Handoff(id, Err(error))
                                if *id == f.message && error == router::TRANSIENT_HELD)
                                })
                                .count();
                            (held >= 2)
                                .then_some(())
                                .ok_or_else(|| "legacy hold has not survived a retry".into())
                        },
                        Duration::from_secs(8),
                        "keep an unmarked reservation across retries",
                    )
                    .await
                    .unwrap();
                    assert_eq!(read_delivery(), json!("Reserved"));
                    assert_eq!(f.gateway_posts.history_reads(), 0);
                }
                assert_eq!(
                    f.gateway_posts.post_count(f.channel, notice),
                    usize::from(!existing)
                );
                lock.rollback().await.unwrap();
                poll_within(
                    async || {
                        let empty = crate::services::discord::mailbox_snapshot(&f.shared, channel)
                            .await
                            .queue_depth()
                            == 0;
                        (empty && f.effects.load(Ordering::SeqCst) == 1)
                            .then_some(())
                            .ok_or_else(|| "original has not finished".into())
                    },
                    Duration::from_secs(7),
                    "run the restored original once",
                )
                .await
                .unwrap();
                assert_eq!(
                    f.gateway_posts.post_count(f.channel, notice) + usize::from(existing),
                    1
                );
            })
        })
        .await;
    }
}

async fn move_on_input(f: &Fixture, parent: u64, revision: i64, target: &str) -> i64 {
    use crate::db::channel_home_preferences as homes;
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, cleanup, custody,
    };
    let provider = f.shared.provider.as_str();
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let policy = OwnerIdentity::new(provider, &parent.to_string());
    assert!(matches!(
        homes::write(pool, &policy, revision, uuid::Uuid::new_v4(), Some(target))
            .await
            .unwrap(),
        homes::WriteOutcome::Applied(_)
    ));
    let id = OwnerIdentity::new(provider, &f.channel.to_string());
    let old = if target == "mac-a" { "peer" } else { "mac-a" };
    let mut payload =
        output::tests::payload(id.raw_channel_id(), &(90101 + revision).to_string(), target);
    payload.provider = provider.into();
    let pending = custody::stage(
        pool,
        custody::StageRequest {
            payload: &payload,
            home_revision: 0,
            wait_generation: Some(revision),
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    assert!(
        cleanup::request(pool, &id, (old, revision), pending, target, 12)
            .await
            .unwrap()
    );
    let due = cleanup::due(pool, provider, old).await.unwrap();
    let claim = cleanup::claim(pool, &due[0]).await.unwrap().unwrap();
    assert!(
        cleanup::respond(pool, &claim, cleanup::Response::Ended)
            .await
            .unwrap()
    );
    assert!(
        custody::promote(
            pool,
            pending,
            target,
            Some((old, revision)),
            custody::SwitchReadiness::NormalEnd
        )
        .await
        .unwrap()
    );
    pending
}

async fn check_owner_returns(f: &mut Fixture, parent: u64) {
    use crate::services::discord::runtime_bootstrap::owner_execution;
    let provider = &f.shared.provider;
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let name = provider.as_str();
    let _local = enforce_intake_routing_on("mac-a");
    let ch = f.channel;
    let prepare = || parts_with_rest(&f.shared, provider, None, Some(f.discord.http.clone()));
    f.release.add_permits(1);
    wait_for_writer(ch).await;
    let initial = execution::tests::admission(pool, name, ch, "peer").await;
    origin(pool, name, ch, "peer", initial).await;
    assert!(
        outbox::mark_done(pool, initial, "owner-http")
            .await
            .unwrap()
    );
    for round in 0..2 {
        let delivery = move_on_input(f, parent, round * 2, "mac-a").await;
        let row = outbox::claim_pending_for_target_except(pool, "mac-a", name, "worker", &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.id, delivery);
        assert!(
            outbox::mark_accepted(pool, delivery, "worker")
                .await
                .unwrap()
        );
        assert!(
            outbox::mark_spawned(pool, delivery, "worker")
                .await
                .unwrap()
        );
        let input = crate::services::discord::router::replay_admission::discord_input(
            name,
            ch,
            row.user_msg_id.parse().unwrap(),
            [],
            &row.user_text,
        );
        let start = || {
            crate::services::cluster::intake_router_hook::owner_record::input_start::admit_source(
                pool,
                &input,
                None,
                Some(json!(["queue", round, 1])),
                cutover::intake_route::input_writer,
            )
        };
        assert!(!start().await.unwrap().unwrap().local);
        owner_execution::refresh(provider, Some(pool)).await;
        let parts = prepare();
        assert!(!start().await.unwrap().unwrap().local);
        let io = parts.io.clone();
        let handles = host::start_managed(
            ShadowProvider::parse(name).unwrap(),
            false,
            execution_candidates()
                .into_iter()
                .filter(|(id, _, _)| *id == ch)
                .collect(),
            || parts,
        );
        f.handles.extend(handles);
        wait_for_writer(ch).await;
        assert!(start().await.unwrap().unwrap().local);
        let port = io.port_for(ch).await.unwrap();
        let stamp = port.output_scope().and_then(|scope| scope.stamp());
        let post = || {
            port.post_origin_reply(
                ch,
                format!("answer {round}"),
                stamp.clone(),
                Some((90101 + round * 2) as u64),
                None,
                true,
            )
        };
        let sent = post().await;
        assert!(matches!(sent, PostOutcome::Created(_)), "{sent:?}");
        let away = move_on_input(f, parent, round * 2 + 1, "peer").await;
        assert!(matches!(post().await, PostOutcome::Withheld(_)));
        owner_execution::refresh(provider, Some(pool)).await;
        origin(pool, name, ch, "peer", away).await;
        assert!(outbox::mark_done(pool, away, "owner-http").await.unwrap());
    }
    let posts = f.discord.posts.lock().unwrap();
    assert_eq!(posts.len(), 2);
    for (i, post) in posts.iter().enumerate() {
        assert_eq!(post["content"], format!("answer {i}"));
        assert_eq!(
            post["message_reference"]["message_id"],
            (90101 + 2 * i).to_string()
        );
    }
}

#[tokio::test]
async fn i9307_owner_change_thread_posts_once_on_each_return_pg() {
    const CASE: &str =
        "boot_input_gateway_tests::i9307_owner_change_thread_posts_once_on_each_return_pg";
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::i9307_owner_change_thread_posts_once_on_each_return_pg"
    )) {
        return;
    }
    for (provider, parent) in [
        (ProviderKind::Claude, 73369940),
        (ProviderKind::Codex, 73369942),
    ] {
        provider_scenario(
            CASE,
            parent + 1,
            Some(parent),
            (provider, &[]),
            None,
            false,
            |f| Box::pin(check_owner_returns(f, parent)),
        )
        .await;
    }
}

#[tokio::test]
async fn i9307_owner_change_recovers_withheld_reply_once_pg() {
    use crate::services::discord::runtime_bootstrap::owner_execution;
    use crate::services::tui_o::shadow::{UnitKey, UnitKind};
    use crate::services::tui_o::writer::{
        deliver::{ChannelWriter, Step},
        pieces::{Derived, PieceWork},
        reply_anchor::ReplyRef,
    };
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::i9307_owner_change_recovers_withheld_reply_once_pg"
    )) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Codex;
    let ch = 73369945;
    let _selection = select(&provider, ch, "local", "local");
    let (_registry, shared) = runtime(&pool, provider.clone(), ch, "gateway").await;
    let discord = Discord::new().await;
    let prepare = || parts_with_rest(&shared, &provider, None, Some(discord.http.clone()));
    let parts = prepare();
    parts.gate.acquired();
    let port = parts.io.port_for(ch).await.unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
        .unwrap()
        .unwrap();
    let era = store
        .begin_fixture_era(&[ch], chrono::Utc::now(), |channel| {
            Ok(Initialized {
                channel,
                policy_parent: None,
                initial_binding_seq: None,
                sources: vec![],
                initial_anchor: 100,
                build_digest: "test".into(),
                at: chrono::Utc::now(),
            })
        })
        .unwrap();
    let delivery = execution::tests::admission(&pool, "codex", ch, "local").await;
    origin(&pool, "codex", ch, "local", delivery).await;
    let mut writer = ChannelWriter::new(
        store.open_channel(&era, ch).unwrap().unwrap(),
        parts.gate,
        port,
        parts.io.lease(),
        parts.io.alarms(),
    );
    let reply = Derived::Piece(PieceWork {
        unit_key: UnitKey {
            channel_id: ch,
            provider: ShadowProvider::Codex,
            native_key: "first".into(),
            kind: UnitKind::Body,
        },
        index: 0,
        payload: "saved answer".into(),
        tool_card_members: vec![],
        notice_origin: None,
        reply: Some(ReplyRef::Fixed(90100)),
    });
    assert_eq!(writer.deliver(&reply).await, Step::Stopped);
    drop(writer);
    assert!(discord.posts.lock().unwrap().is_empty());
    for _ in 0..2 {
        owner_execution::refresh(&provider, Some(&pool)).await;
        let mut handles = host::start_managed(
            ShadowProvider::Codex,
            false,
            execution_candidates(),
            prepare,
        );
        wait_for_writer(ch).await;
        crate::test_support::wait::await_within(
            handles.pop().unwrap().stop_and_join(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        let posts = discord.posts.lock().unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0]["content"], "saved answer");
        assert_eq!(posts[0]["message_reference"]["message_id"], "90100");
    }
    pool.close().await;
}
