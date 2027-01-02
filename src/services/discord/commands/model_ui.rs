use poise::serenity_prelude as serenity;

use super::model_options::{ModelPickerOptionSpec, display_model_value};
use crate::domain::provider::ProviderKind;

pub(super) fn provider_card_color(provider: &ProviderKind) -> u32 {
    provider
        .descriptor()
        .map_or(0x5865F2, |entry| entry.card_color)
}

pub(super) fn build_model_picker_summary_lines(
    provider: &ProviderKind,
    model: &str,
    auto: bool,
    pending: Option<&str>,
    notice: Option<&str>,
) -> [String; 3] {
    let scope = if auto { "지금 대화의" } else { "현재" };
    let pending = pending
        .and_then(|s| s.split_once('|'))
        .map(|(ai, value)| format!("{ai} · {}", display_model_value(value)));
    [
        format!("{scope} AI · {}", provider.display_name()),
        format!("{scope} 모델 · `{}`", display_model_value(model)),
        notice
            .or(pending.as_deref())
            .unwrap_or("AI와 모델을 선택한 뒤 저장하세요.")
            .into(),
    ]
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
        let options = build_model_picker_options(entries);
        assert_eq!(options.len(), count.min(25));
        assert_eq!(
            serde_json::to_value(&options[8]).unwrap()["value"],
            "model-9"
        );
    }
}
