use super::super::{Data, Error, commands, serenity};
use adk_runtime::services::discord_http::admitted;

pub(in crate::services::discord) fn slash_commands() -> Vec<poise::Command<Data, Error>> {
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

pub(in crate::services::discord) async fn register(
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
        let commands = slash_commands();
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
}
