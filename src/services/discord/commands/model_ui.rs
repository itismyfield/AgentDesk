use poise::serenity_prelude as serenity;

use crate::domain::provider::ProviderKind;
use crate::services::discord::model_catalog::{
    DEFAULT_PICKER_VALUE, ModelCatalogEntry, SOURCE_PROVIDER_DEFAULT, is_default_picker_value,
    is_valid_discord_select_option_value, known_models,
};

const DISCORD_SELECT_MENU_OPTION_LIMIT: usize = 25;
const EXPLICIT_MODEL_OPTION_LIMIT: usize = DISCORD_SELECT_MENU_OPTION_LIMIT - 1;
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

fn display_model_value(raw: &str) -> &str {
    match raw {
        "(default)" | "system default" => "default",
        other => other,
    }
}

pub(super) fn build_model_picker_summary_lines(
    provider: &ProviderKind,
    effective_model: &str,
    effective_source: &str,
    pending_model: Option<&str>,
    override_model: Option<&str>,
    replaces_own_effort: bool,
    notice: Option<&str>,
) -> [String; 3] {
    let model = if effective_source == SOURCE_PROVIDER_DEFAULT
        && effective_model.eq_ignore_ascii_case("default")
    {
        provider
            .default_model_behavior()
            .runtime_model
            .unwrap_or(effective_model)
    } else {
        effective_model
    };
    let status = match (notice, pending_model) {
        (Some(notice), _) => notice.to_owned(),
        (_, Some(value)) if is_default_picker_value(value) => {
            if override_model.is_some() {
                "기본값 복귀 대기".to_string()
            } else {
                "기본 설정 유지".to_string()
            }
        }
        (_, Some(value))
            if override_model.is_some_and(|current| current.eq_ignore_ascii_case(value)) =>
        {
            if replaces_own_effort {
                "저장하면 기존 effort를 지우고 모델 이름의 등급을 써요".to_string()
            } else {
                "현재 오버라이드 유지".to_string()
            }
        }
        (_, Some(value)) => format!("`{}` 저장 대기", display_model_value(value)),
        (_, None) if override_model.is_some() => "채널 오버라이드 적용 중".to_string(),
        (_, None) => "기본 설정 사용 중".to_string(),
    };
    [
        format!("Provider : `{}`", provider.as_str()),
        format!("Current Model : `{}`", display_model_value(model)),
        format!("현재 작업 상태 : {status}"),
    ]
}

fn default_picker_option_description(
    provider: &ProviderKind,
    default_model: &str,
    default_source: &str,
) -> String {
    if default_source != SOURCE_PROVIDER_DEFAULT {
        return format!("오버라이드 해제 -> {default_model} ({default_source})");
    }
    let behavior = provider.default_model_behavior();
    let source = behavior.source_label;
    match behavior.runtime_model {
        Some(model) => format!(
            "오버라이드 해제 -> {} ({source})",
            display_model_value(model)
        ),
        None => format!("오버라이드 해제 -> {source}"),
    }
}

pub(super) fn build_model_picker_option_specs(
    provider: &ProviderKind,
    pending_model: Option<&str>,
    override_model: Option<&str>,
    default_model: &str,
    default_source: &str,
) -> Vec<ModelPickerOptionSpec> {
    let selected = match pending_model {
        Some(value) if is_default_picker_value(value) => None,
        Some(value) if is_valid_discord_select_option_value(value) => Some(value),
        _ => override_model.filter(|value| is_valid_discord_select_option_value(value)),
    };
    let option = |entry: ModelCatalogEntry| ModelPickerOptionSpec {
        selected: selected.is_some_and(|value| value.eq_ignore_ascii_case(&entry.value)),
        value: entry.value.into_owned(),
        label: truncate_picker_text(&entry.label),
        description: truncate_picker_text(&entry.description),
    };
    let mut entries = known_models(provider)
        .into_iter()
        .filter(|entry| is_valid_discord_select_option_value(&entry.value));
    let mut options: Vec<_> = entries
        .by_ref()
        .take(EXPLICIT_MODEL_OPTION_LIMIT)
        .map(option)
        .collect();
    if options.is_empty() {
        options.push(ModelPickerOptionSpec {
            value: DEFAULT_PICKER_VALUE.to_string(),
            label: "기본값".to_string(),
            description: truncate_picker_text(&default_picker_option_description(
                provider,
                default_model,
                default_source,
            )),
            selected: false,
        });
    }
    if let Some(value) = selected
        && !options
            .iter()
            .any(|entry| entry.value.eq_ignore_ascii_case(value))
    {
        if let Some(entry) = entries.find(|entry| entry.value.eq_ignore_ascii_case(value)) {
            options.pop();
            options.push(option(entry));
        } else {
            options.push(ModelPickerOptionSpec {
                value: value.to_owned(),
                label: truncate_picker_text(value),
                description: "현재 설정 · 목록에 없는 모델".to_string(),
                selected: true,
            });
        }
    }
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
    for (p, label) in [
        (ProviderKind::Claude, "Claude"),
        (ProviderKind::Codex, "Codex"),
        (ProviderKind::Antigravity, "Gemini"),
    ] {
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
            let value = format!("{}|{}", p.as_str(), entry.value);
            if !is_valid_discord_select_option_value(&value) {
                continue;
            }
            options.push(
                serenity::CreateSelectMenuOption::new(
                    truncate_picker_text(&format!("{label} · {}", entry.label)),
                    value,
                )
                .description(entry.description)
                .default_selection(entry.selected || selected.is_some_and(is_default_picker_value)),
            );
        }
    }
    options
}
