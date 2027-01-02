macro_rules! authorize_command {
    ($ctx:ident, $command:expr) => {
        let (user, data) = ($ctx.author(), $ctx.data());
        if !$crate::services::chat::settings::check_auth(
            $crate::domain::ids::UserId::new(user.id.get()),
            &user.name,
            &data.shared,
            &data.token,
        )
        .await
        {
            return Ok(());
        }
        log_command_received!($ctx.channel_id().get(), &user.name, $command);
    };
}

use crate::services::chat::actions::*;

#[path = "commands/autocomplete.rs"]
pub mod autocomplete;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "commands/cancel_backstop_tests.rs"]
pub mod cancel_backstop_tests;
#[path = "commands/control/cancel_queued.rs"]
mod cancel_queued;
#[path = "commands/command_policy.rs"]
mod command_policy;
#[path = "commands/config.rs"]
pub mod config;
#[path = "commands/diagnostics/mod.rs"]
pub mod diagnostics;
#[path = "commands/fast_mode.rs"]
mod fast_mode;
#[path = "commands/find.rs"]
mod find;
#[path = "commands/help.rs"]
mod help;
#[path = "commands/message_menu.rs"]
pub mod message_menu;
#[path = "commands/model_picker.rs"]
mod model_picker;
#[path = "commands/model_ui.rs"]
mod model_ui;
#[path = "commands/node.rs"]
pub mod node;
#[path = "commands/receipt.rs"]
mod receipt;
#[path = "commands/registration.rs"]
pub mod registration;
#[path = "commands/restart.rs"]
pub mod restart;
#[path = "commands/session.rs"]
pub mod session;
#[path = "commands/sidecar.rs"]
mod sidecar;
#[path = "commands/skill.rs"]
mod skill;
#[path = "commands/system_prompt.rs"]
pub mod system_prompt;
#[path = "commands/text_commands.rs"]
pub mod text_commands;
#[path = "commands/tool_call.rs"]
mod tool_call;
#[path = "commands/tui_passthrough.rs"]
pub mod tui_passthrough;
#[path = "commands/tuimode.rs"]
mod tuimode;
#[path = "commands/usage_footer.rs"]
mod usage_footer;
