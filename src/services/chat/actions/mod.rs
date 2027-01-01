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
pub mod autocomplete;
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
#[path = "config/channel.rs"]
pub mod config_channel;
pub mod control;
#[path = "../../discord/commands/diagnostics/mod.rs"]
pub mod diagnostics;
pub mod effort;
#[path = "../../discord/commands/fast_mode.rs"]
mod fast_mode;
#[path = "../../discord/commands/find.rs"]
mod find;
#[path = "../../discord/commands/help.rs"]
mod help;
#[path = "../../discord/commands/message_menu.rs"]
pub mod message_menu;
#[path = "../../discord/commands/model_picker.rs"]
mod model_picker;
#[path = "../../discord/commands/model_ui.rs"]
mod model_ui;
pub mod move_node;
#[path = "../../discord/commands/node.rs"]
pub mod node;
#[path = "node/choice.rs"]
pub mod node_choice;
#[path = "system_prompt.rs"]
pub mod prompt_reconstruct;
pub mod provider_settings;
#[path = "../../discord/commands/receipt.rs"]
mod receipt;
#[path = "../../discord/commands/registration.rs"]
pub mod registration;
pub mod reports;
#[path = "../../discord/commands/restart.rs"]
pub mod restart;
#[cfg(unix)]
pub mod restart_hosted;
pub mod resume_key;
#[path = "../../discord/commands/session.rs"]
pub mod session;
mod session_details;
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
#[cfg(unix)]
#[path = "tui_passthrough/compact.rs"]
pub mod tui_compact;
#[path = "tui_passthrough/effort.rs"]
mod tui_effort;
#[path = "tui_passthrough/hosted_settings.rs"]
pub mod tui_hosted_settings;
#[cfg(test)]
#[path = "tui_passthrough/hosted_settings_tests.rs"]
mod tui_hosted_settings_tests;
#[path = "../../discord/commands/tui_passthrough.rs"]
pub mod tui_passthrough;
#[path = "../../discord/commands/tuimode.rs"]
pub(in crate::services::chat) mod tuimode;
#[cfg(unix)]
pub use tuimode::resume_interrupted;
#[path = "../../discord/commands/usage_footer.rs"]
mod usage_footer;
pub mod waiting_owner;

pub mod channel_settings {
    pub mod notices {
        use crate::domain::provider::ProviderKind;
        pub const COMPACT: &str = "/compact";
        pub const COMPACT_STARTED: &str = "압축을 시작했어요.";
        pub const SESSION_CHANGED: &str = "채널의 세션이 바뀌었어요.";
        pub const SESSION_CLEARED: &str = "초기화된 세션이에요.";
        pub const NO_SESSION: &str = "실행 중인 세션이 없어요.";
        pub const NO_RECORD: &str = "현재 세션의 실행 기록을 확인하지 못했어요.";
        pub const NO_NUMBER: &str = "실행 중인 세션의 번호를 찾지 못했어요.";
        pub const NO_HOST: &str = "세션의 실행 컴퓨터를 확인하지 못했어요.";
        pub const KEEP_CHAT: &str = "지금 대화는 그대로 이어져요.";
        pub const NEXT_SESSION: &str = "다음 세션부터 적용돼요.";
        pub const RESTART_BUSY: &str = "다른 재시작 요청을 처리하고 있어요.";
        pub fn next_tui(provider: &ProviderKind) -> String {
            let name = provider.display_name();
            format!("다음에 {name} TUI를 시작할 때 적용돼요.")
        }
        pub fn compact_refused(reason: &str) -> String {
            let reason = reason.trim_end_matches('.');
            format!("{COMPACT}를 전달하지 않았어요. {reason}.")
        }
        pub fn compact_busy(reason: &str) -> String {
            compact_refused(&format!("{reason}현재 작업이 끝난 뒤 다시 시도해 주세요."))
        }
        pub fn prompt_ready_timeout_notice(provider: &ProviderKind) -> String {
            let name = provider.display_name();
            compact_busy(&format!(
                "{name} 입력 준비 시간이 지났어요. 자동 재시도는 없어요. "
            ))
        }
        pub fn live_session_required_notice(provider: &ProviderKind) -> String {
            let name = provider.display_name();
            format!("{COMPACT}를 쓰려면 이 채널에서 먼저 {name} 대화를 시작하거나 이어 주세요.")
        }
        pub fn unsupported_effort(level: &str) -> String {
            let object = match level {
                "medium" | "minimal" | "none" => "을",
                _ => "를",
            };
            format!("이 채널에서는 추론 강도 `{level}`{object} 지원하지 않아요.")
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

    pub const NEXT: &str = "다음 글부터 적용돼요.";
    pub const AFTER_REPLY: &str = "지금 답이 끝난 뒤 보내는 글부터 적용돼요.";
    pub(in crate::services::chat) const RESET: &str =
        "다음 글을 처리하기 전에 세션을 초기화해요. 앞 대화 맥락은 사라지고 새 세션부터 적용돼요.";
    pub(super) const EFFORT_REFUSED: &str = "추론 강도를 바꾸지 않았어요.";
    pub(in crate::services::chat) const NO_CHANGE: &str = "바뀐 설정은 없어요.";

    pub(in crate::services::chat) enum Change<'a> {
        Model(Option<&'a str>),
        Effort(&'a str),
        Fast(bool),
    }

    impl Change<'_> {
        fn notice(&self, action: &str) -> String {
            let setting = match self {
                Self::Model(None) => "모델을 기본값으로".into(),
                Self::Model(Some(model)) => format!("모델을 `{model}`로"),
                Self::Effort("기본값") => "추론 강도를 기본값으로".into(),
                Self::Effort(level) => format!("추론 강도를 `{level}`로"),
                Self::Fast(true) => "빠른 모드를 켜짐으로".into(),
                Self::Fast(false) => "빠른 모드를 꺼짐으로".into(),
            };
            format!("{setting} {action}.")
        }

        pub(in crate::services::chat) fn saved(&self) -> String {
            self.notice("저장했어요")
        }

        pub(super) fn applied(&self) -> String {
            self.notice("적용했어요")
        }
    }

    pub(in crate::services::chat) fn unchanged(value: &str) -> String {
        match value {
            "기본값" => format!("이미 기본값이에요. {NO_CHANGE}"),
            _ => format!("이미 `{value}`예요. {NO_CHANGE}"),
        }
    }

    pub(in crate::services::chat) fn save_failed(name: &str, error: std::io::Error) -> String {
        let reason = crate::services::chat::prompt::text_trim::command_reason(error);
        format!("{name} 저장하지 못했어요. {reason}")
    }

    pub(super) fn effort_saved(
        result: std::io::Result<bool>,
        level: &str,
        applies: &str,
    ) -> SettingResult {
        use SettingOutcome::*;
        match result {
            Ok(true) => (
                Deferred,
                format!("{} {applies}", Change::Effort(level).saved()),
            ),
            Ok(false) => (Unchanged, unchanged(level)),
            Err(error) => (Failed, save_failed("추론 강도를", error)),
        }
    }
}

pub use control::clear_report::SESSION_CLEARED_RESPONSE;

pub(in crate::services::chat) use text_command_match::is_text_command;

pub(in crate::services::chat) use super::models::{
    provider_supports_model_override, validate_model_input,
};
#[cfg(any(test, feature = "test-support"))]
pub use crate::services::chat::actions::effort::{channel_model_and_effort, update_channel_effort};
#[cfg(any(test, feature = "test-support"))]
pub use crate::services::chat::actions::reports::{build_health_report, build_status_report};
pub use control::clear_audit::ClearCommand;
#[cfg(any(test, feature = "test-support"))]
pub use control::clear_channel_session_state;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use control::reset_channel_provider_state;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use session::session_choices;
#[cfg(any(test, feature = "test-support"))]
pub use text_commands::handle_text_command;

pub(super) use super::models::effort_capability;
#[cfg(unix)]
pub mod effort_restart;

#[cfg(unix)]
pub(in crate::services::chat) use crate::services::chat::actions::restart_hosted::resume as resume_hosted;
#[cfg(unix)]
pub(in crate::services::chat) use crate::services::chat::actions::restart_hosted::seed_permit as hosted_seed_permit;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use crate::services::chat::actions::restart_hosted::{
    probe_restart_seed_admitted_for_tests, probe_restart_seed_for_tests,
};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use restart::{SayProbe, restart_channel_probed_for_tests};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use restart::{restart_channel_for_tests, switch_mode_for_tests, switch_terminal_for_tests};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use tuimode::native::admit_with as admit_mode_for_tests;
