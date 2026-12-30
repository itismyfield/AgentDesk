use poise::serenity_prelude as serenity;

use crate::domain::provider::ProviderKind;
use crate::services::chat::models::{
    DEFAULT_PICKER_VALUE, SOURCE_PROVIDER_DEFAULT, is_default_picker_value,
    is_valid_discord_select_option_value, known_models,
};

const DISCORD_SELECT_MENU_TEXT_LIMIT: usize = 100;

pub(super) fn provider_card_color(provider: &ProviderKind) -> u32 {
    match provider {
        ProviderKind::Claude => 0xD97706,
        ProviderKind::Codex => 0x10B981,
        ProviderKind::Antigravity => 0x7C3AED,
        ProviderKind::Unsupported(_) => 0x5865F2,
    }
}

fn truncate_picker_text(raw: &str) -> String {
    raw.chars().take(DISCORD_SELECT_MENU_TEXT_LIMIT).collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ModelPickerOptionSpec {
    pub value: String,
    pub label: String,
    pub description: String,
    pub selected: bool,
}

pub(super) fn build_model_picker_summary_lines(
    provider: &ProviderKind,
    model: &str,
    pending: Option<&str>,
    notice: Option<&str>,
) -> [String; 3] {
    let pending = pending
        .filter(|s| s.contains('|'))
        .map(|s| s.replace('|', " · "));
    [
        format!("현재 AI · {}", provider.display_name()),
        format!("현재 모델 · `{model}`"),
        notice
            .or(pending.as_deref())
            .unwrap_or("AI와 모델을 선택한 뒤 저장하세요.")
            .into(),
    ]
}

pub(super) fn build_model_picker_option_specs(
    provider: &ProviderKind,
    pending_model: Option<&str>,
    override_model: Option<&str>,
    default_model: &str,
    default_source: &str,
) -> Vec<ModelPickerOptionSpec> {
    let selected = pending_model.or(override_model);
    let mut options: Vec<_> = known_models(provider)
        .into_iter()
        .filter(|e| is_valid_discord_select_option_value(&e.value))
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
            description: truncate_picker_text(&format!("{default_source} · {default_model}")),
            selected: selected.is_some_and(is_default_picker_value),
        });
    }
    options.sort_by_key(|e| !e.selected);
    options
}

pub(super) fn build_model_picker_options(
    provider: &ProviderKind,
    pending_model: Option<&str>,
    override_model: Option<&str>,
    default_model: &str,
    default_source: &str,
) -> Vec<serenity::CreateSelectMenuOption> {
    let mut options = Vec::new();
    for p in super::session::PROVIDERS {
        let label = p.display_name();
        let active = &p == provider;
        let selected = pending_model.and_then(|raw| match raw.split_once('|') {
            Some((id, value)) => (id == p.as_str()).then_some(value),
            None => active.then_some(raw),
        });
        let entries = build_model_picker_option_specs(
            &p,
            selected,
            override_model.filter(|_| active && pending_model.is_none()),
            if active { default_model } else { "default" },
            if active {
                default_source
            } else {
                SOURCE_PROVIDER_DEFAULT
            },
        );
        for entry in entries.into_iter().take(8) {
            let value = if active {
                entry.value.to_string()
            } else {
                format!("{}|{}", p.as_str(), entry.value)
            };
            if !is_valid_discord_select_option_value(&value) {
                continue;
            }
            options.push(
                serenity::CreateSelectMenuOption::new(
                    truncate_picker_text(&format!("{label} · {}", entry.label)),
                    value,
                )
                .description(entry.description)
                .default_selection(entry.selected),
            );
        }
    }
    options
}
