use super::super::{Data, Error};
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude as serenity;

pub fn slash_commands() -> Vec<poise::Command<Data, Error>> {
    let mut slash_commands = vec![
        super::session::cmd_resume(),
        super::diagnostics::cmd_status(),
        super::text_commands::cmd_clear(),
        super::text_commands::cmd_stop(),
        super::control::cancel_queued::cmd_cancel_queued(),
        super::skill::cmd_skill(),
        super::model_picker::cmd_model(),
        super::node::cmd_node(),
        super::sidecar::cmd_sidecar(),
        super::fast_mode::cmd_fast(),
        super::tool_call::cmd_tool_call(),
        poise::Command {
            description: Some(
                "/thinking on|off|status — 이 채널의 생각 줄을 켜거나 끄거나 상태를 봅니다".into(),
            ),
            ..super::tool_call::cmd_thinking()
        },
        super::tui_passthrough::cmd_effort(),
        super::tui_passthrough::cmd_compact(),
    ];
    slash_commands.extend([
        super::diagnostics::cmd_queue(),
        super::diagnostics::cmd_health(),
        super::find::cmd_find(),
        super::config::cmd_allowall(),
        super::receipt::cmd_usage(),
        super::usage_footer::cmd_usage_footer(),
        super::help::cmd_help(),
        super::system_prompt::cmd_system_prompt(),
        super::restart::cmd_restart(),
        super::restart::cmd_terminal(),
        super::tuimode::cmd_tuimode(),
    ]);
    slash_commands
}

pub fn command_bot_commands() -> Vec<poise::Command<Data, Error>> {
    let mut commands = slash_commands();
    commands.extend(super::message_menu::commands());
    commands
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

pub async fn register(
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
#[path = "registration/slash_command_registration_tests"]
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
