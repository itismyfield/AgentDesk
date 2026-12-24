use poise::serenity_prelude as serenity;

use crate::services::discord::model_catalog::{
    DEFAULT_PICKER_VALUE, ModelCatalogEntry, SOURCE_PROVIDER_DEFAULT, is_default_picker_value,
    is_valid_discord_select_option_value, known_models,
};
use crate::services::provider::ProviderKind;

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

pub(super) fn display_model_value(raw: &str) -> String {
    match raw {
        "(default)" | "system default" => "default".to_string(),
        other => other.to_string(),
    }
}

fn effective_model_display(
    provider: &ProviderKind,
    effective_model: &str,
    effective_source: &str,
) -> String {
    if effective_source == SOURCE_PROVIDER_DEFAULT
        && effective_model.eq_ignore_ascii_case("default")
    {
        if let Some(runtime_model) = provider.default_model_behavior().runtime_model {
            return display_model_value(runtime_model);
        }
    }

    display_model_value(effective_model)
}

pub(super) fn has_pending_model_change(
    pending_model: Option<&str>,
    override_model: Option<&str>,
) -> bool {
    match pending_model {
        None => false,
        Some(value) if is_default_picker_value(value) => override_model.is_some(),
        Some(pending) => {
            !override_model.is_some_and(|current| current.eq_ignore_ascii_case(pending))
        }
    }
}

fn build_model_picker_runtime_status(
    pending_model: Option<&str>,
    override_model: Option<&str>,
    notice: Option<&str>,
) -> String {
    if let Some(notice) = notice {
        return notice.to_string();
    }

    match pending_model {
        Some(value) if is_default_picker_value(value) && override_model.is_some() => {
            "기본값 복귀 대기".to_string()
        }
        Some(value) if is_default_picker_value(value) => "기본 설정 유지".to_string(),
        Some(value)
            if override_model.is_some_and(|current| current.eq_ignore_ascii_case(value)) =>
        {
            "현재 오버라이드 유지".to_string()
        }
        Some(value) => format!("`{}` 저장 대기", display_model_value(value)),
        None if override_model.is_some() => "채널 오버라이드 적용 중".to_string(),
        None => "기본 설정 사용 중".to_string(),
    }
}

pub(super) fn build_model_picker_summary_lines(
    provider: &ProviderKind,
    effective_model: &str,
    effective_source: &str,
    pending_model: Option<&str>,
    override_model: Option<&str>,
    notice: Option<&str>,
) -> [String; 3] {
    [
        format!("Provider : `{}`", provider.as_str()),
        format!(
            "Current Model : `{}`",
            effective_model_display(provider, effective_model, effective_source)
        ),
        format!(
            "현재 작업 상태 : {}",
            build_model_picker_runtime_status(pending_model, override_model, notice)
        ),
    ]
}

fn default_picker_option_label() -> String {
    "기본값".to_string()
}

fn default_picker_option_description(
    provider: &ProviderKind,
    default_model: &str,
    default_source: &str,
) -> String {
    match default_source {
        SOURCE_PROVIDER_DEFAULT => match provider.default_model_behavior().runtime_model {
            Some(model) => format!(
                "오버라이드 해제 -> {} ({})",
                display_model_value(model),
                provider.default_model_behavior().source_label
            ),
            None => format!(
                "오버라이드 해제 -> {}",
                provider.default_model_behavior().source_label
            ),
        },
        other => format!("오버라이드 해제 -> {} ({})", default_model, other),
    }
}

fn capped_model_picker_explicit_entries<'a>(
    resolved_models: &'a [ModelCatalogEntry],
    selected_explicit_model: Option<&str>,
) -> Vec<&'a ModelCatalogEntry> {
    let mut entries: Vec<&ModelCatalogEntry> = resolved_models
        .iter()
        .filter(|entry| is_valid_discord_select_option_value(entry.value.as_ref()))
        .take(EXPLICIT_MODEL_OPTION_LIMIT)
        .collect();

    if let Some(selected_value) = selected_explicit_model {
        if let Some(selected_entry) = resolved_models.iter().find(|entry| {
            is_valid_discord_select_option_value(entry.value.as_ref())
                && selected_value.eq_ignore_ascii_case(entry.value.as_ref())
        }) {
            if !entries.iter().any(|entry| {
                entry
                    .value
                    .eq_ignore_ascii_case(selected_entry.value.as_ref())
            }) {
                if entries.len() == EXPLICIT_MODEL_OPTION_LIMIT {
                    entries.pop();
                }
                entries.push(selected_entry);
            }
        }
    }

    entries
}

fn append_unavailable_selected_option(
    options: &mut Vec<ModelPickerOptionSpec>,
    selected_explicit_model: Option<&str>,
) {
    let Some(selected_value) =
        selected_explicit_model.filter(|value| is_valid_discord_select_option_value(value))
    else {
        return;
    };

    if options
        .iter()
        .any(|entry| entry.value.eq_ignore_ascii_case(selected_value))
    {
        return;
    }

    if options.len() == DISCORD_SELECT_MENU_OPTION_LIMIT {
        options.pop();
    }

    options.push(ModelPickerOptionSpec {
        value: selected_value.to_string(),
        label: truncate_picker_text(selected_value),
        description: truncate_picker_text("Current override | Not in current catalog"),
        selected: true,
    });
}

pub(super) fn build_model_picker_option_specs(
    provider: &ProviderKind,
    pending_model: Option<&str>,
    override_model: Option<&str>,
    default_model: &str,
    default_source: &str,
) -> Vec<ModelPickerOptionSpec> {
    let selected_explicit_model = match pending_model {
        Some(value) if is_default_picker_value(value) => None,
        Some(value) if is_valid_discord_select_option_value(value) => Some(value),
        Some(_) => override_model.filter(|value| is_valid_discord_select_option_value(value)),
        None => override_model.filter(|value| is_valid_discord_select_option_value(value)),
    };
    let resolved_models = known_models(provider);
    let mut options = Vec::with_capacity(resolved_models.len());
    options.extend(
        capped_model_picker_explicit_entries(&resolved_models, selected_explicit_model)
            .iter()
            .map(|entry| ModelPickerOptionSpec {
                value: entry.value.to_string(),
                label: truncate_picker_text(&entry.label),
                description: truncate_picker_text(&entry.picker_description()),
                selected: selected_explicit_model
                    .is_some_and(|active| active.eq_ignore_ascii_case(entry.value.as_ref())),
            }),
    );
    if options.is_empty() {
        options.push(ModelPickerOptionSpec {
            value: DEFAULT_PICKER_VALUE.to_string(),
            label: truncate_picker_text(&default_picker_option_label()),
            description: truncate_picker_text(&default_picker_option_description(
                provider,
                default_model,
                default_source,
            )),
            selected: false,
        });
    }
    append_unavailable_selected_option(&mut options, selected_explicit_model);
    options
}

pub(super) fn build_model_picker_options(
    provider: &ProviderKind,
    pending_model: Option<&str>,
    override_model: Option<&str>,
    default_model: &str,
    default_source: &str,
) -> Vec<serenity::CreateSelectMenuOption> {
    build_model_picker_option_specs(
        provider,
        pending_model,
        override_model,
        default_model,
        default_source,
    )
    .iter()
    .map(|entry| {
        serenity::CreateSelectMenuOption::new(entry.label.clone(), entry.value.clone())
            .description(entry.description.clone())
            .default_selection(entry.selected)
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(index: usize) -> ModelCatalogEntry {
        ModelCatalogEntry::owned(
            format!("claude-test-{index}"),
            format!("Claude test {index}"),
            "Test catalog entry".to_string(),
            "Model picker invariant".to_string(),
        )
    }

    #[test]
    fn invariant_model_picker_caps_explicit_entries_and_keeps_selected_catalog_entry() {
        let entries = (0..40).map(entry).collect::<Vec<_>>();
        let selected = "claude-test-39";
        let capped = capped_model_picker_explicit_entries(&entries, Some(selected));

        assert_eq!(capped.len(), EXPLICIT_MODEL_OPTION_LIMIT);
        assert!(
            capped
                .iter()
                .any(|entry| entry.value.eq_ignore_ascii_case(selected))
        );
    }

    #[cfg(unix)]
    #[test]
    fn codex_model_picker_shows_each_installed_model_description() {
        let installed = [
            ("gpt-6.3-astra", "Our most capable and intuitive model."),
            (
                "gpt-6.2-astra",
                "Previous generation model for complex coding and professional work.",
            ),
            (
                "gpt-6.2-sol",
                "Fast, go-to model for coding and everyday work.",
            ),
            (
                "gpt-6.1-terra",
                "Efficient model that excels at visual understanding and computer use.",
            ),
            (
                "gpt-6.1-sol",
                "Previous generation model for coding and everyday work.",
            ),
            (
                "gpt-6-astra",
                "Previous generation model for complex coding and professional work.",
            ),
            ("gpt-6-sol", "Legacy model for coding and everyday work."),
            ("gpt-6-luna", "Fast and affordable model for easier tasks."),
            ("gpt-5.6-luna", "Legacy fast model for simpler tasks."),
        ];
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join(".codex/models_cache.json");
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
        let models = installed.map(|(slug, description)| {
            serde_json::json!({
                "slug": slug,
                "display_name": slug,
                "visibility": "list",
                "description": description,
            })
        });
        std::fs::write(cache, serde_json::json!({"models": models}).to_string()).unwrap();
        let _home = crate::config::TestEnvVarGuard::set_path("HOME", home.path());

        let options = build_model_picker_option_specs(
            &ProviderKind::Codex,
            None,
            None,
            "default",
            SOURCE_PROVIDER_DEFAULT,
        );
        let shown = options
            .iter()
            .map(|option| (option.value.as_str(), option.description.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(shown, installed);
    }
}
