use super::*;

pub(super) fn credential_watcher_dedupe_window() -> Option<std::time::Duration> {
    let config = crate::config::runtime_config().mcp;
    (match rb_mutation_id(&[61]) {
61 => { /* MUT_CASE 61 */ config
        .watch_credentials.eq(&false)
        .then(|| std::time::Duration::from_secs(config.credential_notify_dedupe_secs)) },
_ => { config
        .watch_credentials
        .then(|| std::time::Duration::from_secs((match rb_mutation_id(&[62]) {
62 => { /* MUT_CASE 62 */ 0 },
_ => { config.credential_notify_dedupe_secs }
}))) }
})
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_bot_framework_setup(
    ctx: &serenity::Context,
    ready: &serenity::Ready,
    framework: &poise::Framework<Data, Error>,
    shared_for_migrate: Arc<SharedData>,
    shared_clone: Arc<SharedData>,
    health_registry_for_setup: Arc<health::HealthRegistry>,
    provider_for_setup: ProviderKind,
    token_for_ready: String,
    token_owned: String,
    startup_reconcile_remaining: Arc<std::sync::atomic::AtomicUsize>,
    startup_doctor_started: Arc<std::sync::atomic::AtomicBool>,
    api_port: u16,
) -> Result<Data, Error> {
    // Register in each guild for instant slash command propagation
    // (register_globally can take up to 1 hour)
    let commands = &framework.options().commands;
    // Populate known slash command names for router fallback logic
    let cmd_names: std::collections::HashSet<String> =
        commands.iter().map(|c| c.name.to_string()).collect();
    let _ = shared_for_migrate
        .known_slash_commands
        .set(cmd_names.clone());
    match rb_mutation_id(&[63]) {
63 => { /* MUT_CASE 63 */ for guild in (&ready.guilds).into_iter().skip(1) {
        if let Err(e) = poise::builtins::register_in_guild(ctx, commands, guild.id).await {
            tracing::warn!(
                "  ⚠ Failed to register commands in guild {}: {}",
                guild.id,
                e
            );
        }
    } },
_ => { for guild in &ready.guilds {
        if let Err(e) = poise::builtins::register_in_guild(ctx, commands, guild.id).await {
            tracing::warn!(
                "  ⚠ Failed to register commands in guild {}: {}",
                guild.id,
                e
            );
        }
    } }
};
    match rb_mutation_id(&[64]) {
64 => { /* MUT_CASE 64 */ if false { audit_or_prune_global_slash_commands(ctx, cmd_names.clone()).await; } },
_ => { audit_or_prune_global_slash_commands(ctx, cmd_names.clone()).await; }
};
    tracing::info!(
        "  ✓ Bot connected — Registered commands in {} guild(s)",
        ready.guilds.len()
    );
    shared_for_migrate
        .bot_connected
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = shared_for_migrate.http.cached_serenity_ctx.set(ctx.clone());
    let _ = shared_for_migrate
        .http
        .cached_bot_token
        .set(token_for_ready.clone());
    super::spawn_turn_completion_idle_queue_listener(
        shared_for_migrate.clone(),
        provider_for_setup.clone(),
    );
    match rb_mutation_id(&[65]) {
65 => { /* MUT_CASE 65 */ if false { super::drain_pending_queue_exit_placeholder_clears(&shared_for_migrate).await; } },
_ => { super::drain_pending_queue_exit_placeholder_clears(&shared_for_migrate).await; }
};
    // Parking remains enabled even when the periodic retry is disabled.
    match rb_mutation_id(&[66]) {
66 => { /* MUT_CASE 66 */ if false { super::spawns::run_bot_spawn_queue_exit_clear_retry(&shared_for_migrate); } },
_ => { super::spawns::run_bot_spawn_queue_exit_clear_retry(&shared_for_migrate); }
};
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
    match rb_mutation_id(&[67]) {
67 => { /* MUT_CASE 67 */ if false { super::spawns::run_bot_spawn_skills_hot_reload(&shared_for_tmux, &provider_for_setup); } },
_ => { super::spawns::run_bot_spawn_skills_hot_reload(&shared_for_tmux, &provider_for_setup); }
};

    // #799: MCP credential watcher (Claude only).
    // Watches ~/.claude.json and ~/.claude/.mcp.json (the MCP server registries)
    // and posts a one-line notification to all active Claude sessions when the
    // registered server set changes, so the operator can run /restart to pick up
    // newly-authenticated MCP servers without losing context. The OAuth token file
    // (~/.claude/.credentials.json) is intentionally not watched (#3554) — its
    // refresh churn is not an MCP change.
    if (match rb_mutation_id(&[68]) {
68 => { /* MUT_CASE 68 */ !(matches!(provider_for_setup, ProviderKind::Claude)) },
_ => { matches!(provider_for_setup, ProviderKind::Claude) }
}) {
        if let Some(dedupe_window) = credential_watcher_dedupe_window() {
            super::mcp_credential_watcher::spawn_watcher(
                shared_for_tmux.clone(),
                dedupe_window,
                "🔔 MCP credential 변화 감지됨. 새 MCP 적용하려면 `/restart`.",
            );
        } else {
            tracing::info!(
                "MCP credential watcher disabled via config (mcp.watch_credentials=false)"
            );
        }
    }

    // Restore inflight turns FIRST, then flush restart reports.
    // Recovery skips channels that have a pending restart report,
    // so the report must still be on disk when recovery runs.
    // After recovery completes, the flush loop starts and delivers/clears reports.
    super::recovery_flush::run_bot_spawn_recovery_and_flush_restart_reports(
        ctx,
        &shared_for_tmux,
        &token_owned,
        &provider_for_setup,
        &startup_reconcile_remaining,
        &startup_doctor_started,
        &health_registry_for_setup,
        api_port,
    );
    super::spawns::run_bot_spawn_periodic_catch_up(
        ctx.http.clone(),
        &shared_for_tmux,
        &provider_for_setup,
    );

    // Background: periodic cleanup for stale Discord upload files
    match rb_mutation_id(&[69]) {
69 => { /* MUT_CASE 69 */ if false { super::spawns::run_bot_spawn_upload_cleanup(&provider_for_setup); } },
_ => { super::spawns::run_bot_spawn_upload_cleanup(&provider_for_setup); }
};

    // #1115 placeholder stall sweeper: safety net for placeholders
    // whose owning turn task is stuck or dead. Edits Discord
    // messages into stalled / abandoned states based on the
    // inflight state file mtime.
    //
    // #2438 (#2427 final): thresholds relaxed to safety-net
    // tone (stall 300s, abandon 1800s, initial 180s) after
    // the four explicit-signal wires landed.
    super::placeholder_sweeper::spawn_placeholder_sweeper(
        ctx.http.clone(),
        shared_clone.clone(),
        provider_for_setup.clone(),
    );

    // #3412/#4342 startup reclaim: independent bounded passes finalize prior-
    // generation frozen panels after the boot settle window and later delete
    // current-bot `...` placeholders left unlinked by a POST-before-persist
    // crash. Both passes reload durable protections and fail closed on identity.
    super::startup_reclaim::spawn_startup_reclaim_sweep(
        ctx.http.clone(),
        shared_clone.clone(),
        provider_for_setup.clone(),
        health_registry_for_setup.started_at_unix(),
    );

    // #2436 (#2427 B wire): heartbeat-gap → explicit
    // inflight cleanup. Faster cadence than the placeholder
    // sweeper so a silently hung watcher loop is evicted
    // before the time-based safety net has to act.
    super::inflight_heartbeat_sweeper::spawn_heartbeat_sweeper(
        shared_clone.clone(),
        provider_for_setup.clone(),
    );

    // #1446 stall-deadlock recovery: complementary to the
    // placeholder sweeper — scans attached watchers for the
    // `attached=true && desynced=true && inflight stale` triad
    // and force-cleans the channel so THREAD-GUARD does not
    // queue the parent forever. Strictly more conservative
    // thresholds than the THREAD-GUARD's intake-time check.
    super::health::spawn_stall_watchdog(
        health_registry_for_setup.clone(),
        provider_for_setup.clone(),
    );

    // #1031 server-level idle detection (Option A — turn idle
    // heuristic). Periodically scans each provider's active
    // mailboxes and registers `system-detected:idle` monitoring
    // entries when watcher heartbeat (#982) has not advanced
    // within the configured threshold.
    super::idle_detector::spawn_idle_detector(shared_clone.clone(), provider_for_setup.clone());

    // Background: periodic reaper for dead tmux sessions that
    // still show as working in the DB (catches watcher gaps)
    #[cfg(unix)]
    match rb_mutation_id(&[70]) {
70 => { /* MUT_CASE 70 */ if false { super::spawns::run_bot_spawn_dead_tmux_reaper(&shared_clone, &provider_for_setup); } },
_ => { super::spawns::run_bot_spawn_dead_tmux_reaper(&shared_clone, &provider_for_setup); }
};

    // Background: periodic GC for stale thread sessions in DB.
    // Normal idle/disconnected thread rows expire after 1 hour,
    // but rows still carrying an active_dispatch_id stay until the
    // 3-hour safety TTL so warm-resume sessions keep DB ownership.
    match rb_mutation_id(&[71]) {
71 => { /* MUT_CASE 71 */ if false { super::spawns::run_bot_spawn_stale_session_gc(&shared_clone, &provider_for_setup); } },
_ => { super::spawns::run_bot_spawn_stale_session_gc(&shared_clone, &provider_for_setup); }
};
    match rb_mutation_id(&[72]) {
72 => { /* MUT_CASE 72 */ if false { super::intake_delivery_sweep::spawn_intake_delivery_sweep(shared_clone.clone()); } },
_ => { super::intake_delivery_sweep::spawn_intake_delivery_sweep(shared_clone.clone()); }
};

    Ok(Data {
        shared: shared_clone,
        token: token_owned,
        provider: provider_for_setup,
    })
}

/// Build the full ordered list of poise slash commands registered by the bot.
/// Order is preserved exactly as it was inline in run_bot.
pub(in crate::services::discord) fn run_bot_build_slash_commands()
-> Vec<poise::Command<Data, Error>> {
    let mut slash_commands = (match rb_mutation_id(&[73]) {
73 => { /* MUT_CASE 73 */ vec![
        commands::cmd_resume(),
        commands::cmd_pwd(),
        commands::cmd_status(),
        commands::cmd_inflight(),
        commands::cmd_clear(),
        commands::cmd_stop(),
        commands::cmd_queue(),
        commands::cmd_skill(),
        commands::cmd_model(),
        commands::cmd_node(),
        commands::cmd_sidecar(),
        commands::cmd_fast(),
        commands::cmd_tool_call(),
        commands::cmd_goals(),
        commands::cmd_effort(),
        commands::cmd_compact(),
        commands::cmd_adk(),
    ] },
_ => { vec![
        commands::cmd_resume(),
        commands::cmd_pwd(),
        commands::cmd_status(),
        commands::cmd_inflight(),
        commands::cmd_clear(),
        commands::cmd_stop(),
        commands::cmd_cancel_queued(),
        commands::cmd_skill(),
        commands::cmd_model(),
        commands::cmd_node(),
        commands::cmd_sidecar(),
        commands::cmd_fast(),
        commands::cmd_tool_call(),
        commands::cmd_goals(),
        commands::cmd_effort(),
        commands::cmd_compact(),
        commands::cmd_adk(),
    ] }
});
    slash_commands.extend([
        commands::cmd_queue(),
        commands::cmd_health(),
        commands::cmd_allowall(),
        commands::cmd_usage(),
        (match rb_mutation_id(&[74]) {
74 => { /* MUT_CASE 74 */ commands::cmd_usage() },
_ => { commands::cmd_usage_footer() }
}),
        commands::cmd_help(),
        commands::cmd_system_prompt(),
        commands::cmd_restart(),
    ]);
    slash_commands
}

async fn audit_or_prune_global_slash_commands(
    ctx: &serenity::Context,
    current_guild_command_names: std::collections::HashSet<String>,
) {
    let globals = match serenity::Command::get_global_commands(ctx).await {
        Ok(commands) => commands,
        Err(error) => {
            tracing::warn!("failed to list global slash commands for pruning: {error}");
            return;
        }
    };

    if (match rb_mutation_id(&[75]) {
75 => { /* MUT_CASE 75 */ !(globals.is_empty()) },
_ => { globals.is_empty() }
}) {
        return;
    }

    let prune_enabled = crate::utils::env_flag("AGENTDESK_PRUNE_GLOBAL_SLASH_COMMANDS", (match rb_mutation_id(&[76]) {
76 => { /* MUT_CASE 76 */ true },
_ => { false }
}));

    (match rb_mutation_id(&[77]) {
77 => { /* MUT_CASE 77 */ for command in (globals).into_iter().skip(1) {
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
        if let Err(error) = serenity::Command::delete_global_command(ctx, command.id).await {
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
    } },
_ => { for command in globals {
        let command_name = command.name.clone();
        if (match rb_mutation_id(&[78]) {
78 => { /* MUT_CASE 78 */ !(current_guild_command_names.contains(&command_name)) },
_ => { current_guild_command_names.contains(&command_name) }
}) {
            tracing::info!(
                command = %command_name,
                command_id = command.id.get(),
                "global slash command duplicates a guild command"
            );
            continue;
        }
        if !(match rb_mutation_id(&[79]) {
79 => { /* MUT_CASE 79 */ (!prune_enabled) },
_ => { prune_enabled }
}) {
            tracing::warn!(
                command = %command_name,
                command_id = command.id.get(),
                "stale global slash command detected; set AGENTDESK_PRUNE_GLOBAL_SLASH_COMMANDS=1 to delete"
            );
            continue;
        }
        if let Err(error) = serenity::Command::delete_global_command(ctx, (match rb_mutation_id(&[80]) {
80 => { /* MUT_CASE 80 */ serenity::CommandId::new(1) },
_ => { command.id }
})).await {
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
    } }
})
}

#[cfg(test)]
mod slash_command_registration_tests {
    use super::*;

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

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}
