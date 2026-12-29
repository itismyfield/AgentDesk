macro_rules! authorize_command {
    ($ctx:ident, $command:expr) => {
        let (user, data) = ($ctx.author(), $ctx.data());
        if !$crate::services::discord::check_auth(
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

pub(in crate::services::discord) mod autocomplete;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(super) mod cancel_backstop_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use cancel_backstop_tests::{slash_skill_for_test, while_switching};
mod command_policy;
pub mod config;
pub mod control;
pub mod diagnostics;
mod fast_mode;
mod help;
mod model_picker;
mod model_ui;
pub mod node;
mod receipt;
pub(super) mod registration;
pub mod restart;
pub mod session;
pub mod session_owner;
mod sidecar;
mod skill;
pub mod stop;
pub mod system_prompt;
pub mod text_command_match;
pub mod text_commands;
mod tool_call;
pub mod tui_passthrough;
mod tuimode;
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

    pub(in crate::services::discord) struct Target<'a> {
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
                    crate::services::discord::formatting::tool_markdown::command_reason(error)
                ),
            ),
        }
    }
}

pub use control::clear_report::SESSION_CLEARED_RESPONSE;

pub(in crate::services::discord) use text_command_match::is_text_command;

pub(in crate::services::discord) use super::model_catalog::{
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

pub(super) use super::model_catalog::effort_capability;
#[cfg(unix)]
pub mod effort_restart;

#[cfg(unix)]
pub(in crate::services::discord) use restart::hosted::resume as resume_hosted;
#[cfg(unix)]
pub(in crate::services::discord) use restart::hosted::seed_permit as hosted_seed_permit;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use restart::{SayProbe, restart_channel_probed_for_tests};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use restart::{probe_restart_seed_admitted_for_tests, probe_restart_seed_for_tests};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use restart::{restart_channel_for_tests, switch_mode_for_tests, switch_terminal_for_tests};
