use std::path::Path;

use crate::services::cluster::stream_relay::SourceFileIdentity;
use crate::services::discord::commands::model_ui::build_model_picker_option_specs;
use crate::services::discord::model_catalog::record_current_claude_model_answer;
use crate::services::discord::{ChannelId, SharedData, make_shared_data_for_tests};
use crate::services::provider::ProviderKind;

const SESSION: &str = "80360000-0000-4000-8000-000000000001";
const MODEL: &str = "claude-fable-5-2";

fn options() -> Vec<crate::services::discord::commands::model_ui::ModelPickerOptionSpec> {
    build_model_picker_option_specs(&ProviderKind::Claude, None, None, "default", "default")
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
    if let Some(answer) = crate::services::claude::hosted_turn::first_model_answer_for_test(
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
