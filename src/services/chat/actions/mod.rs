macro_rules! authorize_command {
    ($ctx:ident, $command:expr) => {
        let (user, data) = ($ctx.author(), $ctx.data());
        if !$crate::services::chat::check_auth(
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

macro_rules! log_command_received {
    ($channel_id:expr, $user_name:expr, $command:expr $(, $($fields:tt)+)?) => {
        log_info_event!(
            "discord_command_received",
            channel_id = $channel_id,
            user_name = %$user_name,
            command = %$command,
            $($($fields)+,)?
        );
    };
}

macro_rules! log_info_event {
    ($event:literal, $($fields:tt)*) => {
        tracing::info!(event = $event, $($fields)* $event)
    };
}

#[path = "../../discord/commands/autocomplete.rs"]
pub(in crate::services::chat) mod autocomplete;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "../../discord/commands/cancel_backstop_tests.rs"]
pub(super) mod cancel_backstop_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use cancel_backstop_tests::{slash_skill_for_test, while_switching};
pub mod channel_control;
#[path = "../../discord/commands/command_policy.rs"]
mod command_policy;
#[path = "../../discord/commands/config.rs"]
pub mod config;
pub mod control;
#[path = "../../discord/commands/diagnostics/mod.rs"]
pub mod diagnostics;
#[path = "../../discord/commands/fast_mode.rs"]
mod fast_mode;
#[path = "../../discord/commands/help.rs"]
mod help;
#[path = "../../discord/commands/model_picker.rs"]
mod model_picker;
#[path = "../../discord/commands/model_ui.rs"]
mod model_ui;
#[path = "../../discord/commands/node.rs"]
pub mod node;
#[path = "../../discord/commands/receipt.rs"]
mod receipt;
#[path = "../../discord/commands/registration.rs"]
pub(super) mod registration;
#[path = "../../discord/commands/restart.rs"]
pub mod restart;
#[path = "../../discord/commands/session.rs"]
pub mod session;
pub mod session_owner;
#[path = "../../discord/commands/sidecar.rs"]
mod sidecar;
#[path = "../../discord/commands/skill.rs"]
mod skill;
pub mod stop;
#[path = "../../discord/commands/system_prompt.rs"]
pub mod system_prompt;
pub mod text_command_match;
#[path = "../../discord/commands/text_commands.rs"]
pub mod text_commands;
#[path = "../../discord/commands/tool_call.rs"]
mod tool_call;
#[path = "../../discord/commands/tui_passthrough.rs"]
pub mod tui_passthrough;
#[path = "../../discord/commands/tuimode.rs"]
mod tuimode;
#[path = "../../discord/commands/usage_footer.rs"]
mod usage_footer;

pub mod channel_settings {
    pub mod notices {
        use crate::domain::provider::ProviderKind;
        pub const COMPACT: &str = "/compact";
        pub fn prompt_ready_timeout_notice(provider: &ProviderKind) -> String {
            let name = COMPACT;
            let provider = provider.display_name();
            format!(
                "{name} 명령을 전달하지 않았습니다. {provider}의 입력 준비를 기다리다 시간이 초과됐습니다. 자동 재시도하지 않으니 현재 작업이 끝난 뒤 {name} 명령을 다시 실행해 주세요."
            )
        }

        pub fn live_session_required_notice(provider: &ProviderKind) -> String {
            let provider = provider.display_name();
            let name = COMPACT;
            format!(
                "{name}을 사용하려면 이 채널에서 먼저 {provider} 대화를 시작하거나 이어 주세요."
            )
        }
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum ChannelSetting {
        Model(String),
        Effort(String),
    }

    #[derive(serde::Serialize)]
    #[serde(rename_all = "lowercase")]
    pub enum SettingOutcome {
        Applied,
        Deferred,
        Unchanged,
        Refused,
        Failed,
    }

    pub type SettingResult = (SettingOutcome, String);

    pub(in crate::services::chat) struct Target<'a> {
        pub shared: &'a std::sync::Arc<super::super::SharedData>,
        pub token: &'a str,
        pub channel: crate::domain::ids::ChannelId,
    }

    pub(super) fn effort_saved(
        result: std::io::Result<bool>,
        level: &str,
        applies: &str,
    ) -> SettingResult {
        match result {
            Ok(true) => (
                SettingOutcome::Deferred,
                format!("effort 설정을 저장했습니다: `{level}`. {applies}"),
            ),
            Ok(false) => (
                SettingOutcome::Unchanged,
                format!("effort 설정이 이미 `{level}`입니다. 바꾼 설정이 없습니다."),
            ),
            Err(error) => (
                SettingOutcome::Failed,
                format!(
                    "추론 강도를 저장하지 못했어요. {}",
                    crate::services::chat::formatting::tool_markdown::command_reason(error)
                ),
            ),
        }
    }
}

pub use control::clear_report::SESSION_CLEARED_RESPONSE;

pub(in crate::services::chat) use text_command_match::is_text_command;

pub(in crate::services::chat) use super::models::{
    provider_supports_model_override, validate_model_input,
};
#[cfg(any(test, feature = "test-support"))]
pub use config::{channel_model_and_effort, update_channel_effort};
pub use control::clear_audit::ClearCommand;
#[cfg(any(test, feature = "test-support"))]
pub use control::clear_channel_session_state;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use control::reset_channel_provider_state;
#[cfg(any(test, feature = "test-support"))]
pub use diagnostics::{build_health_report, build_status_report};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use session::session_choices;
#[cfg(any(test, feature = "test-support"))]
pub use text_commands::handle_text_command;

pub(super) use super::models::effort_capability;
#[cfg(unix)]
pub mod effort_restart;

#[cfg(unix)]
pub(in crate::services::chat) use restart::hosted::resume as resume_hosted;
#[cfg(unix)]
pub(in crate::services::chat) use restart::hosted::seed_permit as hosted_seed_permit;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use restart::{SayProbe, restart_channel_probed_for_tests};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use restart::{probe_restart_seed_admitted_for_tests, probe_restart_seed_for_tests};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use restart::{restart_channel_for_tests, switch_mode_for_tests, switch_terminal_for_tests};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use tuimode::native::admit_with as admit_mode_for_tests;
