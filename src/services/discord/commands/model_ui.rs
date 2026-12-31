use poise::serenity_prelude as serenity;

use crate::domain::provider::ProviderKind;
use crate::services::chat::models::{
    AUTO_PICKER_VALUE, DEFAULT_PICKER_VALUE, is_auto_picker_value, is_default_picker_value,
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

fn display_model_value(raw: &str) -> &str {
    match raw {
        "default" | "(default)" | "system default" | DEFAULT_PICKER_VALUE => "기본값",
        AUTO_PICKER_VALUE => "오토",
        other => other,
    }
}

pub(super) fn build_model_picker_summary_lines(
    provider: &ProviderKind,
    model: &str,
    pending: Option<&str>,
    notice: Option<&str>,
) -> [String; 3] {
    let pending = pending
        .and_then(|s| s.split_once('|'))
        .map(|(ai, value)| format!("{ai} · {}", display_model_value(value)));
    [
        format!("현재 AI · {}", provider.display_name()),
        format!("현재 모델 · `{}`", display_model_value(model)),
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
        .filter(|e| {
            is_valid_discord_select_option_value(&e.value) && !is_auto_picker_value(&e.value)
        })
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

pub(super) fn add_auto_picker_option(
    entries: &mut Vec<ModelPickerOptionSpec>,
    mode: Option<bool>,
    pending: Option<&str>,
) {
    let Some(enabled) = mode else { return };
    let selected = pending.map_or(enabled, is_auto_picker_value);
    if selected {
        for entry in entries.iter_mut() {
            entry.selected = false;
        }
    }
    entries.insert(
        0,
        ModelPickerOptionSpec {
            value: AUTO_PICKER_VALUE.into(),
            label: "오토".into(),
            description: "다음 새 대화의 AI, 모델과 추론 강도를 자동으로 골라요.".into(),
            selected,
        },
    );
}

pub(super) fn build_model_picker_options(
    entries: Vec<ModelPickerOptionSpec>,
) -> Vec<serenity::CreateSelectMenuOption> {
    entries
        .into_iter()
        .take(25)
        .map(|entry| {
            serenity::CreateSelectMenuOption::new(entry.label, entry.value)
                .description(entry.description)
                .default_selection(entry.selected)
        })
        .collect()
}

#[test]
fn picker_includes_the_ninth_model_and_caps_each_menu_at_twenty_five() {
    for count in [9, 26] {
        let entries: Vec<_> = (1..=count)
            .map(|i| ModelPickerOptionSpec {
                value: format!("model-{i}"),
                label: format!("Model {i}"),
                description: "Codex".into(),
                selected: false,
            })
            .collect();
        let mut unavailable = entries.clone();
        add_auto_picker_option(&mut unavailable, None, None);
        assert_eq!(unavailable, entries);
        let options = build_model_picker_options(unavailable);
        assert_eq!(options.len(), count.min(25));
        assert_eq!(
            serde_json::to_value(&options[8]).unwrap()["value"],
            "model-9"
        );
        let mut available = entries.clone();
        available[0].selected = true;
        add_auto_picker_option(&mut available, Some(true), None);
        assert_eq!(available[0].value, AUTO_PICKER_VALUE);
        assert!(available[0].selected);
        assert!(available[1..].iter().all(|entry| !entry.selected));
        let options = build_model_picker_options(available);
        assert_eq!(options.len(), (count + 1).min(25));
        assert_eq!(
            serde_json::to_value(&options[0]).unwrap()["value"],
            AUTO_PICKER_VALUE
        );

        let mut manual = entries;
        manual[0].selected = true;
        add_auto_picker_option(&mut manual, Some(true), Some("model-1"));
        assert!(!manual[0].selected);
        assert!(manual[1].selected);
    }
}
