use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::spool::{Cursor, source_key};

/// An earlier execution whose provider runs while `alive`; each `/exit` attempt is counted.
#[derive(Default)]
struct Earlier {
    alive: bool,
    unknown: bool,
    answer: Option<ExitSend>,
    exits_on_send: bool,
    sends: usize,
}

impl EarlierExecution for Earlier {
    fn liveness(&mut self) -> Liveness {
        match (self.unknown, self.alive) {
            (true, _) => Liveness::Unknown("probe failed".into()),
            (false, true) => Liveness::Running,
            (false, false) => Liveness::Ended,
        }
    }

    fn send_exit(&mut self) -> ExitSend {
        self.sends += 1;
        let answer = self.answer.clone().unwrap_or(ExitSend::Sent);
        if answer == ExitSend::Sent && self.exits_on_send {
            self.alive = false;
        }
        answer
    }
}

const WAIT: Duration = Duration::from_millis(60);

#[test]
fn an_earlier_execution_that_outlives_its_exit_stops_the_turn_without_another_exit() {
    let mut earlier = Earlier {
        alive: true,
        ..Earlier::default()
    };
    let error = end_by_exit(&mut earlier, WAIT).unwrap_err();
    assert!(error.contains("did not exit"), "{error}");
    assert_eq!(earlier.sends, 1);
}

#[test]
fn o_reads_only_a_cursor_its_own_bind_would_continue() {
    let _root = TestRuntimeRootGuard::new();
    let channel = 7_503;
    let id = "11111111-1111-4111-8111-111111111111";
    let source = |session: &str, dev: u64, ino: u64| SourceId {
        session_id: session.into(),
        path: Path::new("/tmp/claude/resumed.jsonl").to_path_buf(),
        dev,
        ino,
    };
    let resumed = source(id, 1, 2);
    assert_eq!(o_reads(channel, &resumed), Ok(false), "no store");
    let root = crate::config::runtime_root().unwrap();
    let cursors = root
        .join("o_store")
        .join(channel.to_string())
        .join("cursor");
    std::fs::create_dir_all(&cursors).unwrap();
    assert_eq!(o_reads(channel, &resumed), Ok(false), "no cursor");
    let store = |stored: &SourceId| {
        let cursor = Cursor {
            source: stored.clone(),
            captured_through: 10,
            prefix_hash: "00".into(),
            retired: false,
            transition_cleanup: None,
        };
        let file = cursors.join(format!("{}.json", source_key(stored)));
        std::fs::write(&file, serde_json::to_vec(&cursor).unwrap()).unwrap();
        file
    };
    let file = store(&resumed);
    assert_eq!(o_reads(channel, &resumed), Ok(true));
    assert_eq!(
        o_reads(channel, &source(id, 9, 2)),
        Ok(true),
        "a renumbered dev"
    );
    assert_eq!(
        o_reads(channel, &source(id, 1, 3)),
        Ok(false),
        "another file"
    );
    assert_eq!(o_reads(channel + 1, &resumed), Ok(false), "another channel");
    std::fs::write(&file, "{").unwrap();
    assert!(o_reads(channel, &resumed).is_err(), "torn cursor");
    std::fs::remove_file(&file).unwrap();
    let empty = store(&source("", 1, 2));
    assert_eq!(
        o_reads(channel, &resumed),
        Ok(true),
        "stored with an empty session"
    );
    let other_empty = store(&source("", 5, 2));
    assert!(o_reads(channel, &resumed).is_err(), "two candidates");
    std::fs::remove_file(&empty).unwrap();
    std::fs::remove_file(&other_empty).unwrap();
    store(&source(id, 1, 2));
    store(&source(id, 5, 2));
    assert!(
        o_reads(channel, &resumed).is_err(),
        "two stored variants of one file"
    );
}
