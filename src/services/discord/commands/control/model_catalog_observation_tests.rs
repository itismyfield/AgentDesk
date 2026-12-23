use std::path::Path;

use crate::services::cluster::stream_relay::SourceFileIdentity;
use crate::services::discord::commands::model_ui::build_model_picker_option_specs;
use crate::services::discord::model_catalog::record_current_claude_model_answer;
use crate::services::discord::model_catalog::with_test_claude_catalog_sources;
use crate::services::discord::{ChannelId, SharedData, make_shared_data_for_tests};
use crate::services::provider::ProviderKind;

const SESSION: &str = "80360000-0000-4000-8000-000000000001";
const MODEL: &str = "claude-fable-5-2";

fn options() -> Vec<crate::services::discord::commands::model_ui::ModelPickerOptionSpec> {
    build_model_picker_option_specs(
        &ProviderKind::Claude,
        None,
        None,
        "default",
        "default",
        None,
    )
}

const CHANNEL: u64 = 8_036_001;

fn observe(root: &Path, selector: &str, model: &str, error: bool, session: &str) {
    let shared = make_shared_data_for_tests();
    shared
        .overrides
        .model_overrides
        .insert(ChannelId::new(CHANNEL), selector.into());
    apply(&shared, root, selector, model, error, session);
}

fn apply(
    shared: &SharedData,
    root: &Path,
    selector: &str,
    model: &str,
    error: bool,
    session: &str,
) {
    let old = format!(
        "{}\n",
        serde_json::json!({"type":"assistant", "sessionId":SESSION,
        "message":{"model":"claude-old"}})
    );
    let foreign = serde_json::json!({"type":"assistant", "sessionId":"other-session",
        "message":{"model":"claude-foreign"}});
    let answer = serde_json::json!({"type":"assistant", "sessionId":session,
        "isApiErrorMessage":error, "message":{"model":model}});
    let transcript = root.join("transcript.jsonl");
    std::fs::write(&transcript, format!("{old}{foreign}\n{answer}\n")).unwrap();
    let file = std::fs::File::open(&transcript).unwrap();
    let witness = (
        old.len() as u64,
        file.metadata().unwrap().len(),
        SourceFileIdentity::from_open_file(&file),
    );
    if let Some(answer) = crate::services::claude::herdr_turn::first_model_answer_for_test(
        &transcript,
        SESSION,
        witness,
    ) {
        record_current_claude_model_answer(
            &shared.overrides.model_overrides,
            ChannelId::new(CHANNEL),
            selector,
            &answer,
        );
    }
}

#[tokio::test]
async fn model_catalog_observation_reaches_actual_model_picker() {
    let root = crate::config::TestRuntimeRootGuard::new();
    observe(root.path(), "fable", MODEL, false, SESSION);
    let entries = options();
    let alias = entries.iter().find(|entry| entry.value == "fable").unwrap();
    assert_eq!(alias.label, format!("Fable · {MODEL}"));
    assert!(entries.iter().any(|entry| entry.value == MODEL));
    assert!(
        !entries
            .iter()
            .any(|entry| entry.value == "claude-old" || entry.value == "claude-foreign")
    );
    assert!(entries.len() <= 25);
    assert!(
        entries
            .iter()
            .all(|entry| entry.label.chars().count() <= 100
                && crate::services::discord::model_catalog::is_valid_discord_select_option_value(
                    &entry.value
                ))
    );
    observe(root.path(), "fable", "claude-fable-next", false, SESSION);
    assert_eq!(
        options()
            .iter()
            .find(|entry| entry.value == "fable")
            .unwrap()
            .label,
        "Fable · claude-fable-next"
    );
}

#[test]
fn model_catalog_observation_missing_and_corrupt_files_keep_unversioned_aliases() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let path = root.path().join("runtime/claude_model_observations.json");
    for raw in [None, Some("{"), Some("[]")] {
        if let Some(raw) = raw {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, raw).unwrap();
        }
        let entries = options();
        for (selector, label) in [
            ("fable", "Fable"),
            ("opus", "Opus"),
            ("sonnet", "Sonnet"),
            ("haiku", "Haiku"),
        ] {
            assert_eq!(
                entries
                    .iter()
                    .find(|entry| entry.value == selector)
                    .unwrap()
                    .label,
                label
            );
        }
    }
}

#[tokio::test]
async fn model_catalog_observation_excludes_synthetic_errors_nonaliases_and_foreign_sessions() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let path = root.path().join("runtime/claude_model_observations.json");
    for (selector, model, error, session) in [
        ("fable", "<synthetic>", false, SESSION),
        ("fable", MODEL, true, SESSION),
        (MODEL, MODEL, false, SESSION),
        ("opusplan", MODEL, false, SESSION),
        ("fable", MODEL, false, "other-session"),
    ] {
        observe(root.path(), selector, model, error, session);
        assert!(
            !path.exists(),
            "must exclude {selector} / {model} / error={error} / {session}"
        );
    }
}

fn gateway_file(path: &Path, models: serde_json::Value) {
    let fetched = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    std::fs::write(
        path,
        serde_json::json!({"fetchedAt":fetched,"models":models}).to_string(),
    )
    .unwrap();
}

async fn observed_gateway_picker(shared: bool) {
    let root = crate::config::TestRuntimeRootGuard::new();
    observe(root.path(), "fable", MODEL, false, SESSION);
    let path = root.path().join("gateway.json");
    let mut models = (0..16)
        .map(|index| {
            serde_json::json!({"id":format!("gateway-{index}"),
        "display_name":format!("Gateway {index}")})
        })
        .collect::<Vec<_>>();
    if shared {
        models.push(
            serde_json::json!({"id":MODEL.to_ascii_uppercase(),"display_name":"Gateway winner"}),
        );
    }
    gateway_file(&path, models.into());
    with_test_claude_catalog_sources(
        path,
        root.path().join("runtime/claude_model_observations.json"),
        || {
            let entries = options();
            assert_eq!(
                entries
                    .iter()
                    .find(|entry| entry.value == "fable")
                    .unwrap()
                    .label,
                format!("Fable · {MODEL}")
            );
            let full = entries
                .iter()
                .filter(|entry| entry.value.eq_ignore_ascii_case(MODEL))
                .collect::<Vec<_>>();
            assert_eq!(
                full.len(),
                1,
                "observed ID must survive the picker cap without duplicates"
            );
            assert_eq!(full[0].label, if shared { "Gateway winner" } else { MODEL });
            assert_eq!(entries[8].value.to_ascii_lowercase(), MODEL);
            assert!(entries.len() <= 25);
        },
    );
}

#[tokio::test]
async fn model_catalog_observation_gateway_limit_keeps_new_full_id() {
    for shared_id in [false, true] {
        observed_gateway_picker(shared_id).await;
    }
}

#[test]
fn model_catalog_new_model_save_refuses_a_predecessors_herdr_observation() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(CHANNEL);
    shared
        .overrides
        .model_overrides
        .insert(channel, "fable".into());
    shared
        .overrides
        .model_overrides
        .insert(channel, "opus".into());
    apply(&shared, root.path(), "fable", MODEL, false, SESSION);
    assert!(
        !root
            .path()
            .join("runtime/claude_model_observations.json")
            .exists()
    );
    apply(
        &shared,
        root.path(),
        "opus",
        "claude-opus-next",
        false,
        SESSION,
    );
    assert_eq!(
        options()
            .iter()
            .find(|entry| entry.value == "opus")
            .unwrap()
            .label,
        "Opus · claude-opus-next"
    );
}
