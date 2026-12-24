use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_bot_framework_setup(
    ctx: &serenity::Context,
    ready: &serenity::Ready,
    framework: &poise::Framework<Data, Error>,
    shared_for_migrate: Arc<SharedData>,
    shared_clone: Arc<SharedData>,
    provider_for_setup: ProviderKind,
    token_owned: String,
    reconcile: Arc<ReconcileBarrier>,
) -> Result<Data, Error> {
    let health_registry_for_setup = &reconcile.health_registry;
    drop(publish_ready_and_spawn_slash_registration(
        ctx,
        &shared_for_migrate,
        health_registry_for_setup,
        &framework.options().commands,
        ready.guilds.iter().map(|guild| guild.id).collect(),
    ));
    super::super::decisions::worker::spawn(&shared_for_migrate, health_registry_for_setup.clone());
    super::super::user_pairing::spawn(&shared_for_migrate);
    super::spawn_turn_completion_idle_queue_listener(
        shared_for_migrate.clone(),
        provider_for_setup.clone(),
    );
    super::drain_pending_queue_exit_placeholder_clears(&shared_for_migrate).await;
    // Parking remains enabled even when the periodic retry is disabled.
    super::spawns::run_bot_spawn_queue_exit_clear_retry(&shared_for_migrate);
    health_registry_for_setup
        .register_http(provider_for_setup.as_str().to_string(), ctx.http.clone())
        .await;

    let shared_for_tmux = shared_for_migrate.clone();

    super::footer_retirement::enqueue_completed_singletons(
        &provider_for_setup,
        &shared_for_tmux.token_hash,
    );

    // (Phase 5.1 of intake-node-routing — issue #2007: `run_bot()` starts the
    // intake worker only after the lease result authorizes a registered gateway
    // or standby runtime. No worker bootstrap belongs here.)

    // Background: hot-reload skills on file changes (30s polling)
    // Scans home-level AND all active project-level skill directories.
    super::spawns::run_bot_spawn_skills_hot_reload(&shared_for_tmux, &provider_for_setup);

    // Restore inflight turns FIRST, then flush restart reports.
    // Recovery skips channels that have a pending restart report,
    // so the report must still be on disk when recovery runs.
    // After recovery completes, the flush loop starts and delivers/clears reports.
    super::recovery_flush::run_bot_spawn_recovery_and_flush_restart_reports(
        ctx,
        &shared_for_tmux,
        &token_owned,
        &provider_for_setup,
        &reconcile,
    );
    super::spawns::run_bot_spawn_periodic_catch_up(
        ctx.http.clone(),
        &shared_for_tmux,
        &provider_for_setup,
    );

    // Background: periodic cleanup for stale Discord upload files
    super::spawns::run_bot_spawn_upload_cleanup(&provider_for_setup);

    // Background: periodic GC for stale thread sessions in DB.
    // Normal idle/disconnected thread rows expire after 1 hour,
    // but rows still carrying an active_dispatch_id stay until the
    // 3-hour safety TTL so warm-resume sessions keep DB ownership.
    super::spawns::run_bot_spawn_stale_session_gc(&shared_clone, &provider_for_setup);
    super::intake_delivery_sweep::spawn_intake_delivery_sweep(shared_clone.clone());

    Ok(Data {
        shared: shared_clone,
        token: token_owned,
        provider: provider_for_setup,
    })
}

fn publish_ready_and_spawn_slash_registration(
    ctx: &serenity::Context,
    shared: &Arc<SharedData>,
    health_registry: &Arc<health::HealthRegistry>,
    commands: &[poise::Command<Data, Error>],
    guilds: Vec<serenity::GuildId>,
) -> tokio::task::JoinHandle<()> {
    let cmd_names: std::collections::HashSet<String> =
        commands.iter().map(|c| c.name.to_string()).collect();
    let _ = shared.known_slash_commands.set(cmd_names.clone());
    let _ = shared.http.cached_serenity_ctx.set(ctx.clone());
    shared
        .bot_connected
        .store(true, std::sync::atomic::Ordering::SeqCst);
    super::super::chat_cards::recover(shared, health_registry);
    tracing::info!("  ✓ Bot connected");

    let http = ctx.http.clone();
    let commands = poise::builtins::create_application_commands(commands);
    let gate = shared
        .pg_pool
        .as_ref()
        .map(|_| crate::services::tui_o::ownership::gate(shared.provider.as_str()));
    let epoch = gate.as_ref().and_then(|gate| gate.current().epoch());
    let shared = Arc::downgrade(shared);
    let current = move || {
        use std::sync::atomic::Ordering::SeqCst;
        shared.upgrade().is_some_and(|shared| {
            shared.bot_connected.load(SeqCst)
                && !shared.restart.shutting_down.load(SeqCst)
                && gate
                    .as_ref()
                    .is_none_or(|gate| epoch.is_some() && gate.current().epoch() == epoch)
        })
    };
    tokio::spawn(async move {
        for guild in &guilds {
            if !current() {
                tracing::warn!("slash command registration stopped: gateway no longer current");
                return;
            }
            if let Err(e) = guild.set_commands(&http, commands.clone()).await {
                tracing::warn!("  ⚠ Failed to register commands in guild {}: {}", guild, e);
            }
        }
        if current() {
            audit_or_prune_global_slash_commands(&http, cmd_names, &current).await;
        }
        if current() {
            tracing::info!(
                "  ✓ Bot connected — Registered commands in {} guild(s)",
                guilds.len()
            );
        } else {
            tracing::warn!("slash command registration stopped: gateway no longer current");
        }
    })
}

/// Build the full ordered list of poise slash commands registered by the bot.
/// Order is preserved exactly as it was inline in run_bot.
pub(in crate::services::discord) fn run_bot_build_slash_commands()
-> Vec<poise::Command<Data, Error>> {
    let mut slash_commands = vec![
        commands::cmd_resume(),
        commands::cmd_pwd(),
        commands::cmd_status(),
        commands::cmd_clear(),
        commands::cmd_stop(),
        commands::cmd_cancel_queued(),
        commands::cmd_skill(),
        commands::cmd_model(),
        commands::cmd_node(),
        commands::cmd_sidecar(),
        commands::cmd_fast(),
        commands::cmd_tool_call(),
        poise::Command {
            description: Some(
                "/thinking on|off|status — 이 ACP 채널의 생각 줄을 켜거나 끄거나 상태를 봅니다"
                    .into(),
            ),
            ..commands::cmd_thinking()
        },
        commands::cmd_effort(),
        commands::cmd_compact(),
    ];
    slash_commands.extend([
        commands::cmd_queue(),
        commands::cmd_health(),
        commands::cmd_allowall(),
        commands::cmd_usage(),
        commands::cmd_usage_footer(),
        commands::cmd_help(),
        commands::cmd_system_prompt(),
        commands::cmd_restart(),
    ]);
    slash_commands
}

async fn audit_or_prune_global_slash_commands(
    http: &serenity::Http,
    current_guild_command_names: std::collections::HashSet<String>,
    current: impl Fn() -> bool,
) {
    if !current() {
        return;
    }
    let globals = match serenity::Command::get_global_commands(http).await {
        Ok(commands) => commands,
        Err(error) => {
            tracing::warn!("failed to list global slash commands for pruning: {error}");
            return;
        }
    };

    if globals.is_empty() {
        return;
    }

    let prune_enabled = crate::utils::env_flag("AGENTDESK_PRUNE_GLOBAL_SLASH_COMMANDS", false);

    for command in globals {
        if !current() {
            return;
        }
        let command_name = command.name.clone();
        if current_guild_command_names.contains(&command_name) {
            tracing::info!(
                command = %command_name,
                command_id = command.id.get(),
                "global slash command duplicates a guild command"
            );
            continue;
        }
        if !prune_enabled {
            tracing::warn!(
                command = %command_name,
                command_id = command.id.get(),
                "stale global slash command detected; set AGENTDESK_PRUNE_GLOBAL_SLASH_COMMANDS=1 to delete"
            );
            continue;
        }
        if let Err(error) = serenity::Command::delete_global_command(http, command.id).await {
            tracing::warn!(
                command = %command_name,
                command_id = command.id.get(),
                error = %error,
                "failed to delete stale global slash command"
            );
        } else {
            tracing::info!(
                command = %command_name,
                command_id = command.id.get(),
                "deleted stale global slash command; guild commands remain authoritative"
            );
        }
    }
}

#[cfg(test)]
mod slash_command_registration_tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn delayed_slash_registration_does_not_block_gateway_readiness() {
        use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
        use axum::http::Method;
        use std::sync::atomic::Ordering::SeqCst;
        use tokio::sync::Notify;
        use tokio::time::{Duration, timeout};

        for disconnect in [false, true] {
            let started = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
            let app = axum::Router::new().fallback({
                let (started, release, calls) = (started.clone(), release.clone(), calls.clone());
                move |request: axum::http::Request<axum::body::Body>| {
                    let (started, release, calls) =
                        (started.clone(), release.clone(), calls.clone());
                    async move {
                        let first = {
                            let mut calls = calls.lock().unwrap();
                            calls.push(request.method().clone());
                            calls.len() == 1
                        };
                        if first {
                            started.notify_one();
                            release.notified().await;
                        }
                        axum::Json(serde_json::json!([]))
                    }
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let ctx = discord_mock::serenity_context(
                format!("http://{address}"),
                "ws://127.0.0.1:1".into(),
            )
            .await;
            ctx.http
                .set_application_id(serenity::ApplicationId::new(discord_mock::BOT_ID));
            let shared = crate::services::discord::make_shared_data_for_tests();
            let registry = Arc::new(health::HealthRegistry::new());
            assert!(!shared.bot_connected.load(SeqCst));
            assert!(shared.http.cached_serenity_ctx.get().is_none());
            let registration = publish_ready_and_spawn_slash_registration(
                &ctx,
                &shared,
                &registry,
                &run_bot_build_slash_commands(),
                vec![serenity::GuildId::new(42), serenity::GuildId::new(43)],
            );
            timeout(Duration::from_secs(5), started.notified())
                .await
                .unwrap();
            assert!(!registration.is_finished());
            assert!(shared.bot_connected.load(SeqCst));
            let cached = shared.http.cached_serenity_ctx.get().unwrap();
            assert!(Arc::ptr_eq(&ctx.http, &cached.http));
            assert!(shared.known_slash_commands.get().unwrap().contains("node"));
            assert_eq!(*calls.lock().unwrap(), vec![Method::PUT]);
            if disconnect {
                shared.bot_connected.store(false, SeqCst);
            }
            release.notify_one();
            timeout(Duration::from_secs(5), registration)
                .await
                .unwrap()
                .unwrap();
            let expected = if disconnect {
                vec![Method::PUT]
            } else {
                vec![Method::PUT, Method::PUT, Method::GET]
            };
            assert_eq!(*calls.lock().unwrap(), expected);
            server.abort();
        }
    }

    #[test]
    fn node_command_is_registered() {
        assert!(
            run_bot_build_slash_commands()
                .iter()
                .any(|command| command.name == "node"),
            "/node must be present in the slash command registration vec"
        );
    }
}
