use crate::domain::ids::ChannelId;

use crate::domain::provider::ProviderKind;

pub const DEFAULT_EFFORT: &str = "기본값";
const CLAUDE_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub struct Capability {
    levels: Vec<String>,
    reason: Option<String>,
    ultra: Option<Box<dyn Fn() -> Result<bool, String> + Send>>,
}

impl Capability {
    pub(super) fn listed_levels(self) -> Vec<String> {
        self.levels
    }

    pub fn compatible(&self, level: &str) -> Result<bool, String> {
        if let Some(reason) = &self.reason {
            return Err(reason.clone());
        }
        if level == "ultra"
            && let Some(ask) = &self.ultra
        {
            return ask();
        }
        Ok(!self.lacks(level))
    }

    pub fn supports(&self, level: &str) -> Result<(), String> {
        if self.compatible(level)? {
            Ok(())
        } else if self.ultra.is_some() {
            Err("현재 Claude 모델이나 작업 방식이 ultra를 지원하지 않아 모델은 그대로 둬요.".into())
        } else {
            Err(format!(
                "{} 모델은 그대로 둬요.",
                crate::services::chat::actions::channel_settings::notices::unsupported_effort(
                    level
                )
            ))
        }
    }

    pub fn lacks(&self, level: &str) -> bool {
        !self.levels.is_empty()
            && !self.levels.iter().any(|supported| supported == level)
            && !(level == "ultra" && self.ultra.is_some())
    }

    pub fn choices(&self, prefix: &str) -> Vec<String> {
        let mut levels: Vec<String> = self
            .levels
            .iter()
            .filter(|level| level.starts_with(prefix))
            .cloned()
            .collect();
        if self.ultra.is_some() && "ultra".starts_with(prefix) && self.supports("ultra").is_ok() {
            levels.push("ultra".into());
        }
        levels
    }
}

fn refused(reason: String) -> Capability {
    Capability {
        levels: Vec::new(),
        reason: Some(reason),
        ultra: None,
    }
}

pub fn for_model(
    provider: &ProviderKind,
    model: Option<&str>,
    channel: ChannelId,
    cwd: Option<&std::path::Path>,
) -> Capability {
    use crate::domain::provider::{SettingMethod::*, TuiSetting::*};
    match provider.session_feature(|f| f.effort) {
        Ok(Hosted(LiveTui)) => {
            let (model, cwd) = (model.map(str::to_string), cwd.map(|cwd| cwd.to_path_buf()));
            claude(move || {
                let home = super::super::org_schema::predicted_launch_home(
                    ProviderKind::Claude,
                    Some(channel.get()),
                    "",
                )
                .map_err(|_| "Claude 실행 계정을 알 수 없어 ultra 지원 여부를 확인하지 못했어요. 모델은 그대로 둬요.".to_string())?;
                crate::services::claude::capability_probe::ultracode_available(
                    model.as_deref(),
                    home.as_deref(),
                    cwd.as_deref(),
                )
            })
        }
        Ok(Hosted(RelaunchTui)) => {
            let home = super::super::org_schema::predicted_launch_home(
                ProviderKind::Codex,
                Some(channel.get()),
                "",
            );
            match home {
                Ok(home) => listed(super::effort::codex_supported_efforts(
                    model,
                    home.as_deref(),
                )),
                Err(_) => listed(Err(
                    "Codex 실행 계정을 알 수 없어 추론 강도 지원 여부를 확인하지 못했어요.".into(),
                )),
            }
        }
        Ok(AcpOption) => listed(super::effort::agy_supported_efforts(model, channel.get())),
        Err(reason) => refused(reason.into()),
    }
}

fn claude(ultra: impl Fn() -> Result<bool, String> + Send + 'static) -> Capability {
    Capability {
        levels: CLAUDE_LEVELS.into_iter().map(str::to_string).collect(),
        reason: None,
        ultra: Some(Box::new(ultra)),
    }
}

fn listed(efforts: Result<Vec<String>, String>) -> Capability {
    match efforts {
        Ok(levels) => Capability {
            levels,
            reason: None,
            ultra: None,
        },
        Err(reason) => refused(reason),
    }
}
