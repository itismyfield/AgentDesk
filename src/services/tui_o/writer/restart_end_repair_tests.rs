use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use super::tests::{append_record, end, history, prompt, record, tool};
use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use serde_json::json;

struct Fixture {
    _root: tempfile::TempDir,
    binding: SourceBinding,
    end: RestartEnd,
    opener: CapturedRecord,
    last: CapturedRecord,
    next: CapturedRecord,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let opener = prompt(0, "old-open");
        let last = tool(opener.end);
        let next = prompt(last.end, "new-open");
        let mut bytes = Vec::new();
        for row in [&opener, &last, &next] {
            append_record(&mut bytes, row);
        }
        let path = root.path().join("native.jsonl");
        std::fs::write(&path, &bytes).unwrap();
        let binding = SourceBinding {
            channel_id: 810_923_101,
            provider: ShadowProvider::Claude,
            source: source_id_for("repair-session", &path).unwrap(),
        };
        let end = end(&binding, &opener, &last, &bytes);
        Self {
            _root: root,
            binding,
            end,
            opener,
            last,
            next,
        }
    }

    fn verified(&self) -> VerifiedEnd {
        validated(vec![self.end.clone()], &history(&self.end), &self.binding)
            .unwrap()
            .pop()
            .expect("the exact original end must validate")
    }

    fn opened(&self, ends: Vec<VerifiedEnd>) -> Projection {
        let mut projection = Projection {
            ends,
            ..Projection::default()
        };
        assert!(projection.before(&self.binding, &self.opener).is_none());
        assert!(projection.before(&self.binding, &self.last).is_none());
        projection
    }
}

#[test]
fn anonymous_codex_native_close_cannot_be_closed_again_by_a_physical_end() {
    let root = tempfile::tempdir().unwrap();
    let opener = record(
        0,
        json!({"type":"event_msg","payload":{"type":"task_started"}}),
    );
    let closer = record(
        opener.end,
        json!({"type":"event_msg","payload":{"type":"task_complete"}}),
    );
    let mut bytes = Vec::new();
    append_record(&mut bytes, &opener);
    append_record(&mut bytes, &closer);
    let path = root.path().join("anonymous.jsonl");
    std::fs::write(&path, &bytes).unwrap();
    let binding = SourceBinding {
        channel_id: 810_923_102,
        provider: ShadowProvider::Codex,
        source: source_id_for("anonymous-session", &path).unwrap(),
    };
    let mut end = end(&binding, &opener, &closer, &bytes);
    end.native_turn_id = None;
    let mut projection = Projection {
        ends: validated(vec![end.clone()], &history(&end), &binding).unwrap(),
        ..Projection::default()
    };
    assert!(projection.before(&binding, &opener).is_none());
    assert!(projection.before(&binding, &closer).is_none());
    assert!(
        projection.through(&binding.source, closer.end).is_none(),
        "the anonymous native Idle already ended this turn"
    );
    let window = &projection.windows[&source_key(&binding.source)];
    assert!(window.idle && window.open_after.is_none());
    assert!(!projection.applied.contains(&end.end_id));
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Logs {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}
