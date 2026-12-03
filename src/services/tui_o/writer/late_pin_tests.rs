#![cfg(unix)]

use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::writer::binding::{BindingCause, BindingEvidence};
use std::sync::Mutex;
use tokio::sync::watch;

const CHANNEL: u64 = 6_325_101;
const TMUX: &str = "late-pin-unit";

struct Legacy {
    cursor: Mutex<LegacyCursor>,
    frontier: Mutex<Option<u64>>,
    late_busy: Mutex<bool>,
}

impl LegacyView for Legacy {
    fn started(&self) -> bool {
        true
    }
    fn cursor(&self, _: &str) -> LegacyCursor {
        self.cursor.lock().unwrap().clone()
    }
    fn late_cursor(&self, tmux: &str) -> Result<LegacyCursor, String> {
        if *self.late_busy.lock().unwrap() {
            return Err("source authority busy".into());
        }
        Ok(self.cursor(tmux))
    }
    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        *self.frontier.lock().unwrap()
    }
    fn tail_running(&self, _: &str) -> bool {
        false
    }
}

struct Log(Vec<BindingEvent>);
impl BindingEvents for Log {
    fn binding_events_since(&self, _: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        Ok(self.0.iter().filter(|e| e.seq > after).cloned().collect())
    }
    fn subscribe(&self, _: u64) -> watch::Receiver<u64> {
        watch::channel(1).1
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    eof: u64,
    legacy: Legacy,
    log: Log,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("current.jsonl");
        let rows = [
            serde_json::json!({"type":"user", "uuid":"late-q", "message":{"content":"question"}}),
            serde_json::json!({"type":"assistant", "uuid":"late-a", "apiBlockIndex":0,
                "message":{"id":"late", "content":[{"type":"text", "text":"unique delivered answer"}]}}),
            serde_json::json!({"type":"system", "subtype":"turn_duration", "durationMs":5}),
        ];
        let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(&path, text).unwrap();
        let eof = std::fs::metadata(&path).unwrap().len();
        let source = source_id_for("late-unit", &path).unwrap();
        let at = chrono::Utc::now();
        let log = Log(vec![BindingEvent {
            seq: 1,
            channel_id: CHANNEL,
            provider: ShadowProvider::Claude,
            tmux_session: TMUX.into(),
            execution_nonce: "late-unit".into(),
            record: BindingRecord::Bound {
                old: None,
                new: BindingTarget::Source(source),
                cause: BindingCause::Startup,
                parent_hint: None,
                evidence: BindingEvidence {
                    hook_event: "SessionStart".into(),
                    received_at: at,
                    reclaims: false,
                },
            },
            committed_at: at,
        }]);
        Self {
            _dir: dir,
            path,
            eof,
            log,
            legacy: Legacy {
                cursor: Mutex::new(LegacyCursor::NoPane),
                frontier: Mutex::new(Some(eof)),
                late_busy: Mutex::new(false),
            },
        }
    }
    fn pin(&self) -> Result<Snapshot, Refused> {
        pin_late(&self.legacy, &self.log.0, CHANNEL)
    }
    fn bound(&self) {
        *self.legacy.cursor.lock().unwrap() = LegacyCursor::Bound {
            path: self.path.clone(),
            offset: self.eof,
        };
    }
}

#[test]
fn late_pin_no_pane_delivered_closed_eof_has_no_owed_range() {
    let f = Fixture::new();
    let snapshot = f.pin().unwrap();
    assert_eq!(snapshot.start(), f.eof);
    assert!(snapshot.owed().is_none());
    assert!(snapshot.abandoned().is_none());
    assert_eq!(
        snapshot.recheck(&f.legacy, &f.log, CHANNEL).unwrap().len(),
        1
    );
}
