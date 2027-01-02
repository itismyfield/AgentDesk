use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::models::settings::save_model;
use crate::services::chat::models::{
    DEFAULT_PICKER_VALUE, is_default_picker_value, selectable_models,
};

const SELECT_MENU_TEXT_LIMIT: usize = 100;

fn truncate_picker_text(raw: &str) -> String {
    raw.chars().take(SELECT_MENU_TEXT_LIMIT).collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelPickerOptionSpec {
    pub value: String,
    pub label: String,
    pub description: String,
    pub selected: bool,
}

pub fn display_model_value(raw: &str) -> &str {
    match raw {
        "default" | "(default)" | "system default" | DEFAULT_PICKER_VALUE => "기본값",
        other => other,
    }
}

pub fn build_model_picker_option_specs(
    provider: &ProviderKind,
    pending_model: Option<&str>,
    override_model: Option<&str>,
    default_model: &str,
    default_source: &str,
) -> Vec<ModelPickerOptionSpec> {
    let selected = pending_model.or(override_model);
    let mut options: Vec<_> = selectable_models(provider)
        .map(|e| ModelPickerOptionSpec {
            selected: selected.is_some_and(|s| s.eq_ignore_ascii_case(&e.value)),
            value: e.value.into_owned(),
            description: truncate_picker_text(&e.description),
            label: truncate_picker_text(&e.label),
        })
        .collect();
    if options.is_empty() {
        options.push(ModelPickerOptionSpec {
            value: DEFAULT_PICKER_VALUE.into(),
            label: "기본값".into(),
            description: truncate_picker_text(&format!(
                "{default_source} · {}",
                display_model_value(default_model)
            )),
            selected: selected.is_some_and(is_default_picker_value),
        });
    }
    options.sort_by_key(|e| !e.selected);
    options
}

#[cfg(any(test, feature = "test-support"))]
pub async fn persist_model_picker_notice(
    shared: &std::sync::Arc<crate::services::chat::SharedData>,
    token: &str,
    channel: ChannelId,
    provider: &ProviderKind,
    next: Option<Option<String>>,
) -> std::io::Result<String> {
    persist_model_picker(shared, token, channel, provider, next)
        .await
        .map(|(_, notice)| notice)
}

pub async fn persist_model_picker(
    shared: &std::sync::Arc<crate::services::chat::SharedData>,
    token: &str,
    channel: ChannelId,
    provider: &ProviderKind,
    next: Option<Option<String>>,
) -> std::io::Result<super::channel_settings::SettingResult> {
    use super::channel_settings::SettingOutcome::{Failed, Refused};
    match save_model(shared, token, channel, provider, next).await {
        Ok((Failed | Refused, notice)) => Err(std::io::Error::other(notice)),
        Ok(saved) => Ok(saved),
        Err((_, error)) => Err(error),
    }
}
