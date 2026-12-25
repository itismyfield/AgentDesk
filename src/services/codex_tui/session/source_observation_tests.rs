#![cfg(unix)]

use crate::services::session_host;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{
    CodexHookSourceClaim, CodexHookSourceRejection, CodexRolloutSource, verify_codex_hook_source,
};
use crate::services::codex_tui::rollout_index::lock_cache_for_tests;

fn before_final_identity(hook: impl FnOnce() + 'static) {
    super::BEFORE_FINAL_IDENTITY.set(Some(Box::new(hook)));
}

fn fixture() -> Value {
    let path = Path::new(crate::runtime_layout::REPO_ROOT)
        .join("tests/fixtures/hook_payload/codex-0.157.1.json");
    let text = std::fs::read_to_string(&path).expect("read codex fixture");
    serde_json::from_str(&text).expect("parse codex fixture")
}

fn runs(fixture: &Value) -> &[Value] {
    fixture["runs"].as_array().expect("runs")
}

fn source_for(run: &Value) -> CodexRolloutSource {
    if run["mode"] == "exec" {
        CodexRolloutSource::Exec
    } else {
        CodexRolloutSource::Cli
    }
}

/// Maps a captured `~/.codex/sessions/...` path under a test sessions root.
fn local_path(root: &Path, captured: &str) -> PathBuf {
    let (_, relative) = captured
        .split_once("/.codex/sessions/")
        .expect("captured path under .codex/sessions");
    root.join(relative)
}

fn write_rollout(path: &Path, header: &Value) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, format!("{header}\n{{\"type\":\"event_msg\"}}\n")).expect("write rollout");
}

fn meta_for<'a>(run: &'a Value, session_id: &str) -> &'a Value {
    run["rollout_session_meta"]
        .as_array()
        .expect("meta")
        .iter()
        .find(|record| record["payload"]["id"] == session_id)
        .expect("captured session_meta for hook session")
}

/// Writes every captured rollout header where its hooks said it lives.
fn materialize(root: &Path, fixture: &Value) -> Vec<(String, PathBuf, CodexRolloutSource)> {
    let mut hooks = Vec::new();
    for run in runs(fixture) {
        for event in run["events"].as_array().expect("events") {
            let payload = &event["payload"];
            let id = payload["session_id"]
                .as_str()
                .expect("session_id")
                .to_string();
            let path = local_path(root, payload["transcript_path"].as_str().expect("path"));
            write_rollout(&path, meta_for(run, &id));
            hooks.push((id, path, source_for(run)));
        }
    }
    hooks
}

fn claim<'a>(
    id: &'a str,
    path: Option<&'a Path>,
    expected: CodexRolloutSource,
) -> CodexHookSourceClaim<'a> {
    CodexHookSourceClaim {
        session_id: id,
        transcript_path: path,
        expected_source: expected,
    }
}

fn captured_ids(fixture: &Value) -> (String, String, String) {
    let ids: Vec<String> = runs(fixture)
        .iter()
        .flat_map(|run| run["rollout_session_meta"].as_array().expect("meta"))
        .map(|record| record["payload"]["id"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(ids.len(), 3, "exec, TUI startup, TUI after /clear");
    (ids[0].clone(), ids[1].clone(), ids[2].clone())
}

#[test]
fn rollout_rejection_drops_unused_identity_hook() {
    let fixture = fixture();
    let dir = tempfile::tempdir().unwrap();
    let hooks = materialize(dir.path(), &fixture);
    let (id, path, source) = &hooks[0];
    let header = meta_for(&runs(&fixture)[0], id);
    let mut wrong = header.clone();
    wrong["payload"]["id"] = json!(uuid::Uuid::new_v4().to_string());
    write_rollout(path, &wrong);
    let claim = claim(id, Some(path), *source);
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = calls.clone();
    before_final_identity(move || counter.set(counter.get() + 1));
    assert_eq!(
        verify_codex_hook_source(dir.path(), &claim),
        Err(CodexHookSourceRejection::SessionMetaIdMismatch)
    );
    write_rollout(path, header);
    let verified = verify_codex_hook_source(dir.path(), &claim).unwrap();
    assert_eq!(&verified.session_id, id);
    assert_eq!(calls.get(), 0);
}

#[test]
fn payload_path_naming_another_session_is_rejected() {
    let fixture = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let hooks = materialize(dir.path(), &fixture);
    let (_, startup, cleared) = captured_ids(&fixture);
    let cleared_path = &hooks
        .iter()
        .find(|hook| hook.0 == cleared)
        .expect("clear")
        .1;
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(cleared_path), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::FileNameMismatch));

    let renamed = dir.path().join(format!("session-{startup}.jsonl"));
    std::fs::copy(cleared_path, &renamed).expect("copy");
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&renamed), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::FileNameMismatch));
}

#[cfg(unix)]
#[test]
fn symlinked_payload_path_must_resolve_to_its_own_rollout_inside_the_root() {
    let fixture = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let (_, startup, cleared) = captured_ids(&fixture);
    let header = meta_for(&runs(&fixture)[1], &startup);
    let name = format!("rollout-2026-09-27T21-04-25-{startup}.jsonl");
    let link = dir.path().join("2026/09/27").join(&name);
    std::fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");

    let other_name = dir
        .path()
        .join(format!("rollout-2026-09-27T21-04-26-{cleared}.jsonl"));
    write_rollout(&other_name, header);
    std::os::unix::fs::symlink(&other_name, &link).expect("symlink");
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&link), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::FileNameMismatch));

    let outside = elsewhere.path().join(&name);
    write_rollout(&outside, header);
    std::fs::remove_file(&link).expect("unlink");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&link), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::OutsideSessionsRoot));

    let same_name = dir.path().join("moved").join(&name);
    write_rollout(&same_name, header);
    std::fs::remove_file(&link).expect("unlink");
    std::os::unix::fs::symlink(&same_name, &link).expect("symlink");
    let verified = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&link), CodexRolloutSource::Cli),
    )
    .expect("in-root target with its own name");
    assert_eq!(
        verified.rollout_path,
        same_name.canonicalize().expect("canonical")
    );
}

#[test]
fn payload_path_outside_the_root_or_not_yet_written_is_not_accepted() {
    let fixture = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let (_, startup, _) = captured_ids(&fixture);
    let tui = &runs(&fixture)[1];
    let name = format!("rollout-2026-09-27T21-04-25-{startup}.jsonl");

    let outside = elsewhere.path().join(&name);
    write_rollout(&outside, meta_for(tui, &startup));
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&outside), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::OutsideSessionsRoot));

    let absent = dir.path().join("2026/09/27").join(&name);
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&absent), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::RolloutUnavailable));
    assert!(result.unwrap_err().may_resolve_later());

    for bad in [
        startup.to_uppercase(),
        format!("{{{startup}}}"),
        String::new(),
    ] {
        let result =
            verify_codex_hook_source(dir.path(), &claim(&bad, None, CodexRolloutSource::Cli));
        assert_eq!(
            result,
            Err(CodexHookSourceRejection::InvalidSessionId),
            "{bad}"
        );
    }
}

#[test]
fn rollout_index_with_two_candidates_rejects_instead_of_picking_one() {
    let _index = lock_cache_for_tests();
    let fixture = fixture();
    let tui = &runs(&fixture)[1];
    let (_, startup, _) = captured_ids(&fixture);
    let header = meta_for(tui, &startup);

    let same_name = tempfile::tempdir().expect("tempdir");
    for day in ["2026/09/27", "2026/09/28"] {
        let path = same_name
            .path()
            .join(day)
            .join(format!("rollout-2026-09-27T21-04-25-{startup}.jsonl"));
        write_rollout(&path, header);
    }
    let result = verify_codex_hook_source(
        same_name.path(),
        &claim(&startup, None, CodexRolloutSource::Cli),
    );
    assert_eq!(
        result,
        Err(CodexHookSourceRejection::AmbiguousCandidates(2))
    );
    assert!(!result.unwrap_err().may_resolve_later());

    // A second file that only claims the id in its header still makes the lookup ambiguous.
    let header_only = tempfile::tempdir().expect("tempdir");
    let named = header_only
        .path()
        .join(format!("rollout-2026-09-27T21-04-25-{startup}.jsonl"));
    write_rollout(&named, header);
    let other = header_only.path().join(format!(
        "rollout-2026-09-27T21-04-26-{}.jsonl",
        uuid::Uuid::new_v4()
    ));
    write_rollout(&other, header);
    let result = verify_codex_hook_source(
        header_only.path(),
        &claim(&startup, None, CodexRolloutSource::Cli),
    );
    assert_eq!(
        result,
        Err(CodexHookSourceRejection::AmbiguousCandidates(2))
    );
}

use crate::services::tui_prompt_dedupe::binding_context::{self, PreparedIncarnation};
use sha2::{Digest, Sha256};

fn digest(prompt: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(prompt.as_bytes()))
}

#[test]
fn additive_launch_context_round_trips_with_the_schema_one_old_parser() {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct OldContext {
        schema: u32,
        provider: String,
        created_at: chrono::DateTime<chrono::Utc>,
        execution_nonce: String,
        tmux_session: String,
        channel_id: Option<u64>,
        owner_runtime_root: String,
        host: Option<String>,
        expected_native_session_id: Option<String>,
        launch_mode: String,
        provider_root: Option<PathBuf>,
    }
    let (_runtime, _guards) = binding_context::tests::fixture();
    let prepared = PreparedIncarnation::prepare_pinned(
        "codex",
        "compat-context",
        Some(42),
        None,
        false,
        Some("/synthetic/sessions".into()),
        (Some(digest("한글\nargv")), Some("shadow".into())),
    )
    .unwrap();
    let bytes = std::fs::read(&prepared.path).unwrap();
    let old: OldContext = serde_json::from_slice(&bytes).unwrap();
    let old_json = serde_json::to_value(old).unwrap();
    let new_from_old: binding_context::BindingContext =
        serde_json::from_value(old_json.clone()).unwrap();
    assert_eq!(new_from_old.first_prompt_digest, None);
    assert_eq!(new_from_old.source_policy, None);
    let mut expected = serde_json::to_value(&prepared.context).unwrap();
    expected
        .as_object_mut()
        .unwrap()
        .remove("first_prompt_digest");
    expected.as_object_mut().unwrap().remove("source_policy");
    assert_eq!(old_json, expected);
    assert_eq!(
        serde_json::from_slice::<binding_context::BindingContext>(&bytes).unwrap(),
        prepared.context
    );
    assert_eq!(serde_json::to_value(&new_from_old).unwrap(), old_json);
}
