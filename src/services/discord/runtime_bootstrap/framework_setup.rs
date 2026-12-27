use super::*;
use adk_runtime::services::discord_http::admitted;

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
    let commands = &framework.options().commands;
    if !commands.is_empty() {
        for guild in &ready.guilds {
            register_commands(ctx, guild.id, commands).await;
        }
    }
    tracing::info!("  ✓ Bot connected");
    shared_for_migrate
        .bot_connected
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = shared_for_migrate.http.cached_serenity_ctx.set(ctx.clone());
    let health_registry_for_setup = &reconcile.health_registry;
    super::super::chat_cards::recover(&shared_for_migrate, health_registry_for_setup);
    super::super::decisions::worker::spawn(&shared_for_migrate, health_registry_for_setup.clone());
    super::super::user_pairing::spawn(&shared_for_migrate);
    super::spawn_turn_completion_idle_queue_listener(
        shared_for_migrate.clone(),
        provider_for_setup.clone(),
    );
    health_registry_for_setup
        .register_http(provider_for_setup.as_str().to_string(), ctx.http.clone())
        .await;

    let shared_for_tmux = shared_for_migrate.clone();

    super::spawns::run_bot_spawn_skills_hot_reload(&shared_for_tmux, &provider_for_setup);

    super::recovery_flush::run_bot_spawn_recovery_and_flush_restart_reports(
        ctx,
        &shared_for_tmux,
        &provider_for_setup,
        &reconcile,
    );
    super::spawns::run_bot_spawn_periodic_catch_up(
        ctx.http.clone(),
        &shared_for_tmux,
        &provider_for_setup,
    );

    super::spawns::run_bot_spawn_upload_cleanup(&provider_for_setup);

    super::spawns::run_bot_spawn_stale_session_gc(shared_clone.clone());
    super::intake_delivery_sweep::spawn_intake_delivery_sweep(shared_clone.clone());

    Ok(Data {
        shared: shared_clone,
        token: token_owned,
        provider: provider_for_setup,
    })
}

pub(in crate::services::discord) fn run_bot_build_slash_commands()
-> Vec<poise::Command<Data, Error>> {
    let mut slash_commands = vec![
        commands::cmd_resume(),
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
                "/thinking on|off|status — 이 채널의 생각 줄을 켜거나 끄거나 상태를 봅니다".into(),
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
        commands::cmd_terminal(),
        commands::cmd_tuimode(),
    ]);
    slash_commands
}

async fn sync_slash_commands<'a, F: Future<Output = ()>>(
    test_instance: bool,
    commands: &'a [poise::Command<Data, Error>],
    register: impl FnOnce(&'a [poise::Command<Data, Error>]) -> F,
) {
    if !test_instance {
        register(commands).await;
    }
}

pub(super) async fn register_commands(
    ctx: &serenity::Context,
    guild: serenity::GuildId,
    commands: &[poise::Command<Data, Error>],
) {
    sync_slash_commands(
        crate::config::test_instance::requested(),
        commands,
        |commands| async move {
            if admitted(poise::builtins::register_in_guild(ctx, commands, guild))
                .await
                .is_err()
            {
                tracing::warn!(%guild, "Discord command registration failed");
            }
        },
    )
    .await;
}

#[cfg(test)]
mod slash_command_registration_tests {
    use super::*;

    #[tokio::test]
    async fn only_production_registers_the_full_slash_command_list() {
        let commands = run_bot_build_slash_commands();
        let mut registered = Vec::new();
        for test_instance in [false, true] {
            sync_slash_commands(test_instance, &commands, |sent| {
                registered.push(sent.iter().map(|cmd| cmd.name.clone()).collect::<Vec<_>>());
                std::future::ready(())
            })
            .await;
            assert_eq!(
                registered,
                [commands
                    .iter()
                    .map(|cmd| cmd.name.clone())
                    .collect::<Vec<_>>()]
            );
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
