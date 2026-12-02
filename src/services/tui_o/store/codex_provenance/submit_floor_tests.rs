use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
#[cfg(test)]
use crate::services::tui_o::shadow::capture::SourceCapture;
#[cfg(test)]
use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource};
#[cfg(test)]
use crate::services::tui_o::store::codex_provenance::{CODEX_PROVENANCE_FILE, SIDECAR_IO, Sidecar};
#[cfg(test)]
use crate::services::tui_o::store::tests::{enabled, initialized};
#[cfg(test)]
use crate::services::tui_o::store::{ChannelStore, STORE_DIR_NAME};
#[cfg(test)]
use crate::services::tui_o::writer::owed::{Reevaluation, reevaluate};
use std::path::{Path, PathBuf};

pub fn native_file(root: &Path) -> SourceId {
    let path = root.join("native.jsonl");
    let line = serde_json::json!({"type":"session_meta","payload":{
        "id":"native-session", "cwd":"/project", "source":"cli"}});
    std::fs::write(&path, format!("{line}\n")).unwrap();
    source_id_for("native-session", &path).unwrap()
}

pub fn launch(channel: u64, source: &SourceId) -> PreparedLaunch {
    PreparedLaunch {
        context: BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: "execution-future".into(),
            tmux_session: "test-pane".into(),
            channel_id: Some(channel),
            owner_runtime_root: "/runtime/owner".into(),
            host: None,
            expected_native_session_id: Some(source.session_id.clone()),
            launch_mode: "resume".into(),
            provider_root: source.path.parent().map(Path::to_path_buf),
            first_prompt_digest: Some(format!("sha256:{}", "a".repeat(64))),
            source_policy: Some("verified".into()),
            resume_start: None,
        },
        episode: TurnEpisodeRef {
            channel_id: channel,
            user_message_id: 30,
            request_owner_id: 8,
            turn_nonce: "turn-future".into(),
            native_turn_id: String::new(),
        },
    }
}

pub fn native_floor(launch: PreparedLaunch, cursor: &Cursor) -> NativeFloor {
    let execution = ExecutionProofRef {
        owner_runtime_root: launch.context.owner_runtime_root.clone(),
        tmux_session: launch.context.tmux_session.clone(),
        execution_nonce: launch.context.execution_nonce.clone(),
        proof_seq: 4,
        source: cursor.source.clone(),
    };
    NativeFloor::capture(launch, execution, cursor, 1).unwrap()
}

pub fn terminal(floor: &NativeFloor) -> CodexEpisodeSpan {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&floor.canonical_source.path)
        .unwrap();
    for kind in ["task_started", "task_complete"] {
        let record = serde_json::json!({"type":"event_msg","payload":{
            "type":kind, "turn_id":"native-future"}});
        writeln!(file, "{record}").unwrap();
    }
    let mut episode = floor.launch.episode.clone();
    episode.native_turn_id = "native-future".into();
    CodexEpisodeSpan {
        execution: floor.execution.clone(),
        episode,
        delivery_channel_id: floor.launch.episode.channel_id,
        offset_authority_channel_id: floor.launch.episode.channel_id,
        generation_mtime_ns: 1,
        start: floor.through,
        end: Some(file.metadata().unwrap().len()),
    }
}

#[cfg(test)]
struct Fixture {
    root: tempfile::TempDir,
    store: ChannelStore,
    floor: NativeFloor,
}

#[cfg(test)]
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let source = native_file(root.path());
        let owner = enabled(root.path());
        let era = owner
            .begin_fixture_era(&[7], chrono::Utc::now(), |c| Ok(initialized(c, Vec::new())))
            .unwrap();
        let mut store = owner.open_channel(&era, 7).unwrap().unwrap();
        store.attach_source(&source).unwrap();
        let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(1 << 20) else {
            panic!("capture failed")
        };
        store.append_spool(&batch, &capture.prefix_hash()).unwrap();
        let floor = native_floor(launch(7, &source), store.cursor(&source).unwrap());
        Self { root, store, floor }
    }

    fn path(&self) -> PathBuf {
        self.root
            .path()
            .join(STORE_DIR_NAME)
            .join("7")
            .join(CODEX_PROVENANCE_FILE)
    }

    fn document(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.path()).unwrap()).unwrap()
    }
}

#[cfg(test)]
fn old_evidence(floor: &NativeFloor) -> CodexProvenance {
    let mut a = CodexEpisodeSpan {
        execution: floor.execution.clone(),
        episode: floor.launch.episode.clone(),
        delivery_channel_id: 7,
        offset_authority_channel_id: 7,
        generation_mtime_ns: 1,
        start: 0,
        end: Some(floor.through),
    };
    a.episode.user_message_id = 10;
    a.episode.turn_nonce = "old-closed".into();
    a.episode.native_turn_id = "old-native".into();
    let mut b = a.clone();
    b.start = floor.through;
    b.end = None;
    b.episode.user_message_id = 20;
    b.episode.turn_nonce = "old-open".into();
    b.episode.native_turn_id = "open-native".into();
    let deny = super::super::CodexEpisodeDeny {
        execution: a.execution.clone(),
        episode: a.episode.clone(),
    };
    CodexProvenance {
        schema: 1,
        channel: 7,
        spans: vec![a, b],
        denies: vec![deny],
    }
}

fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push((
                    path.strip_prefix(root).unwrap().to_owned(),
                    std::fs::read(path).unwrap(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

#[test]
fn s2a_first_explicit_prepare_preserves_schema1_order_identity_ranges_and_denies() {
    let mut fixture = Fixture::new();
    let old = old_evidence(&fixture.floor);
    std::fs::write(fixture.path(), serde_json::to_vec(&old).unwrap()).unwrap();
    let before = tree(fixture.root.path());
    assert_eq!(
        reevaluate(&mut fixture.store, &mut []).unwrap(),
        Reevaluation::Present { attributed: 0 }
    );
    assert_eq!(
        tree(fixture.root.path()),
        before,
        "read-side migration is forbidden"
    );
    fixture
        .store
        .prepare_codex_floor(SubmitFloor::NativeFloor(Box::new(fixture.floor.clone())))
        .unwrap();
    let next = fixture.document();
    assert_eq!(next["schema"], 2);
    assert_eq!(next["spans"], serde_json::to_value(&old.spans).unwrap());
    assert_eq!(next["denies"], serde_json::to_value(&old.denies).unwrap());
    assert_eq!(next["floors"].as_array().unwrap().len(), 1);
    assert!(
        serde_json::from_value::<CodexProvenance>(next.clone()).is_err(),
        "fixed old decoder rejects schema2"
    );
    assert!(matches!(
        fixture.store.codex_provenance(),
        Sidecar::Present(_)
    ));
    let bytes = std::fs::read(fixture.path()).unwrap();
    fixture
        .store
        .prepare_codex_floor(SubmitFloor::NativeFloor(Box::new(fixture.floor.clone())))
        .unwrap();
    assert_eq!(
        std::fs::read(fixture.path()).unwrap(),
        bytes,
        "retry preserves the exact evidence"
    );
}

#[test]
fn s2b1a_strict_old_reader_rejects_schema2_and_unknown_schema1_without_writes() {
    let mut fixture = Fixture::new();
    fixture
        .store
        .prepare_codex_floor(SubmitFloor::NativeFloor(Box::new(fixture.floor.clone())))
        .unwrap();
    let before = tree(fixture.root.path());
    assert!(
        matches!(fixture.store.read_codex_schema1(), Sidecar::Unavailable(_)),
        "the old reader cannot decode the gated schema2 envelope"
    );
    assert_eq!(tree(fixture.root.path()), before);
    let old = old_evidence(&fixture.floor);
    let mut value = serde_json::to_value(&old).unwrap();
    value["future"] = true.into();
    std::fs::write(fixture.path(), serde_json::to_vec(&value).unwrap()).unwrap();
    let before = tree(fixture.root.path());
    assert!(matches!(
        fixture.store.read_codex_schema1(),
        Sidecar::Unavailable(_)
    ));
    assert_eq!(tree(fixture.root.path()), before);
    std::fs::write(fixture.path(), serde_json::to_vec(&old).unwrap()).unwrap();
    assert_eq!(
        fixture.store.read_codex_schema1(),
        Sidecar::Present(super::super::ValidatedCodexProvenance::checked(7, old).unwrap())
    );
}
