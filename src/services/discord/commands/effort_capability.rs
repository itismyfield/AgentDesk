//! Effort choices share the same capability check as settings mutations.
use poise::serenity_prelude::ChannelId;

use crate::services::provider::ProviderKind;

const CLAUDE_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub(in crate::services::discord) struct Capability {
    levels: Vec<String>,
    reason: Option<String>,
    /// Whether Claude ultra can turn on. Asked only when ultra is at stake: asking runs the CLI.
    ultra: Option<Box<dyn Fn() -> Result<bool, String> + Send>>,
}

impl Capability {
    pub(in crate::services::discord) fn supports(&self, level: &str) -> Result<(), String> {
        if self.levels.iter().any(|supported| supported == level) {
            return Ok(());
        }
        if level == "ultra"
            && let Some(ask) = &self.ultra
        {
            return match ask()? {
                true => Ok(()),
                false => Err("현재 Claude 모델/워크플로에서 ultra를 지원하지 않아 변경하지 않았습니다. 모델은 그대로 유지됩니다.".into()),
            };
        }
        // A reason about ultra, or about a channel with no levels at all, answers only for those.
        let reason = (level == "ultra" || self.levels.is_empty())
            .then(|| self.reason.as_ref())
            .flatten();
        Err(reason.cloned().unwrap_or_else(|| {
            format!(
                "현재 채널 모델은 effort `{level}`를 지원하지 않습니다. 모델은 그대로 유지됩니다."
            )
        }))
    }

    /// Whether the model is known to lack `level`: its levels are listed and `level` is not one,
    /// and no answer about ultra is still to be asked. Unknown support is not a refusal.
    pub(in crate::services::discord) fn lacks(&self, level: &str) -> bool {
        !self.levels.is_empty()
            && !self.levels.iter().any(|supported| supported == level)
            && !(level == "ultra" && self.ultra.is_some())
    }

    /// The supported levels that start with `prefix`, the only ones `/effort` suggests.
    pub(in crate::services::discord) fn choices(&self, prefix: &str) -> Vec<String> {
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

/// A channel that takes no level at all, for `reason`.
pub(in crate::services::discord) fn refused(reason: String) -> Capability {
    Capability {
        levels: Vec::new(),
        reason: Some(reason),
        ultra: None,
    }
}

/// The levels the next launch of `model` on `channel` takes, `cwd` being the folder it starts in.
pub(in crate::services::discord) fn for_model(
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
                .map_err(|_| "Claude 실행 계정을 확정하지 못해 ultra 지원을 확인하지 못했습니다. 모델은 그대로 유지됩니다.".to_string())?;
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
                Ok(home) => listed(
                    super::super::model_catalog::effort::codex_supported_efforts(
                        model,
                        home.as_deref(),
                    ),
                ),
                Err(_) => listed(Err(
                    "Codex 실행 계정을 확정하지 못해 effort 지원을 확인하지 못했습니다.".into(),
                )),
            }
        }
        Ok(AcpOption) => listed(super::super::model_catalog::effort::agy_supported_efforts(
            model,
            channel.get(),
        )),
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
        Err(reason) => Capability {
            levels: Vec::new(),
            reason: Some(reason),
            ultra: None,
        },
    }
}
