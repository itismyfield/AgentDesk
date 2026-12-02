use super::projection::ReadBackProjection;
use super::submit_floor::{NativeFloor, SubmitFloor, tests as fixture};
use super::*;
use crate::services::tui_o::shadow::capture::SourceCapture;
use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource};
use crate::services::tui_o::store::tests::{enabled, initialized};
use crate::services::tui_prompt_dedupe::codex_verified::provenance::decisions::{
    CheckpointReason, PersistenceReason as P,
};

struct Fixture {
    root: tempfile::TempDir,
    store: ChannelStore,
    floor: NativeFloor,
}
impl Fixture {
    fn new(ahead: bool) -> Self {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let source = fixture::native_file(root.path());
        let owner = enabled(root.path());
        let era = owner
            .begin_fixture_era(&[7], chrono::Utc::now(), |c| Ok(initialized(c, Vec::new())))
            .unwrap();
        let mut store = owner.open_channel(&era, 7).unwrap().unwrap();
        store.attach_source(&source).unwrap();
        let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(1 << 20) else {
            panic!("native capture")
        };
        store.append_spool(&batch, &capture.prefix_hash()).unwrap();
        if ahead {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&source.path)
                .unwrap();
            writeln!(
                file,
                "{}",
                serde_json::json!({"type":"world_state","payload":{"full":true}})
            )
            .unwrap();
        }
        let floor =
            fixture::native_floor(fixture::launch(7, &source), store.cursor(&source).unwrap());
        Self { root, store, floor }
    }
    fn path(&self) -> std::path::PathBuf {
        self.root.path().join("o_store/7/codex_provenance")
    }
    fn prepare(&mut self) {
        self.store
            .prepare_codex_floor(SubmitFloor::NativeFloor(Box::new(self.floor.clone())))
            .unwrap();
    }
    fn read(&self) -> ReadBackProjection {
        self.store.codex_read_back(self.floor.execution()).unwrap()
    }
    fn deny(&self) -> CodexEpisodeDeny {
        CodexEpisodeDeny {
            execution: self.floor.execution().clone(),
            episode: fixture::launch(7, &self.floor.execution().source).episode,
        }
    }
}

#[test]
fn p5a2_schema1_readback_is_owned_and_read_only() {
    let mut f = Fixture::new(false);
    let span = fixture::terminal(&f.floor);
    let original = CodexProvenance {
        schema: 1,
        channel: 7,
        spans: vec![span.clone()],
        denies: vec![],
    };
    let bytes = serde_json::to_vec(&original).unwrap();
    std::fs::write(f.path(), &bytes).unwrap();
    let read = f.read();
    assert_eq!(read.evidence().spans(), std::slice::from_ref(&span));
    assert!(read.evidence().floors().is_empty());
    assert_eq!(std::fs::read(f.path()).unwrap(), bytes);
    let deny = CodexEpisodeDeny {
        execution: span.execution.clone(),
        episode: span.episode.clone(),
    };
    let mut wrong_owner = deny.clone();
    wrong_owner.episode.request_owner_id += 1;
    assert_eq!(
        f.store.record_codex_deny(wrong_owner).unwrap_err(),
        P::IdentityMismatch
    );
    assert_eq!(std::fs::read(f.path()).unwrap(), bytes);
    f.store.record_codex_deny(deny.clone()).unwrap();
    assert!(
        read.evidence().denies().is_empty(),
        "owned read-back cannot change beneath a consumer"
    );
    let next = f.read();
    assert_eq!(next.evidence().denies(), &[deny]);
    assert_eq!(next.evidence().spans(), &[span]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(f.path()).unwrap()).unwrap()["schema"],
        2
    );
}

struct Hook;
impl Drop for Hook {
    fn drop(&mut self) {
        mutation::COMMIT_HOOK.with(|slot| slot.borrow_mut().take());
    }
}
