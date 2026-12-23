use std::io::Write;
use std::os::unix::fs::MetadataExt;

use serde_json::json;

use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;

#[test]
fn a_long_held_herdr_turn_ends_on_its_own_abort() {
    let poll_budget = 256 * 1024;
    let root = tempfile::tempdir().unwrap();
    let event =
        |kind: &str, id: &str| json!({"type":"event_msg","payload":{"type":kind,"turn_id":id}});
    let opener = event("task_started", "owned");
    let foreign = event("turn_aborted", "another");
    let own = event("turn_aborted", "owned");
    for kib in [70, 1100] {
        let path = root.path().join(format!("long-{kib}.jsonl"));
        let mut file = std::fs::File::create(&path).unwrap();
        let header = json!({"type":"session_meta","payload":{"id":"parent"}});
        writeln!(file, "{header}").unwrap();
        writeln!(file, "{opener}").unwrap();
        let reasoning = json!({
            "type":"response_item",
            "payload":{"type":"reasoning","summary":"x".repeat(1024)}
        });
        for _ in 0..kib {
            writeln!(file, "{reasoning}").unwrap();
        }
        writeln!(file, "{foreign}").unwrap();
        write!(file, "{own}").unwrap();
        let file_len = file.metadata().unwrap().len();
        let binding = SourceBinding {
            channel_id: 78,
            provider: ShadowProvider::Codex,
            source: source_id_for("parent", &path).unwrap(),
        };
        let mut reader = InputFacts::open_observation_at(binding, 0).unwrap();
        let mut polls = 0;
        while reader.observation_progress().0 < file_len {
            let before = reader.observation_progress();
            let fact = reader.poll(poll_budget).unwrap();
            let after = reader.observation_progress();
            assert!(after.0 > before.0);
            assert!(after.1 - before.1 <= poll_budget);
            assert_ne!(fact.state, TurnState::Idle);
            assert_eq!(reader.last_close_aborted(), None);
            polls += 1;
            assert!(polls < 10, "{kib} KiB never reached the partial abort");
        }
        assert!(kib < 1024 || polls > 4, "{kib} KiB read over {polls} polls");
        writeln!(file).unwrap();
        assert_eq!(reader.poll(poll_budget).unwrap().state, TurnState::Idle);
        assert_eq!(reader.last_close_aborted(), Some(true));
        assert!(reader.events().iter().any(|event| matches!(
            event,
            Ordered::Closed { native_turn_id: Some(id), aborted: true, .. } if id == "owned"
        )));
        let bytes = std::fs::read(&path).unwrap();
        std::fs::rename(&path, path.with_extension("prior")).unwrap();
        std::fs::write(&path, bytes).unwrap();
        assert!(reader.poll(poll_budget).is_err());
    }
}

#[test]
fn a_held_turn_ends_only_on_the_turn_its_reader_saw() {
    let root = tempfile::tempdir().unwrap();
    let event = |kind: &str, id: &str| {
        format!(
            "{}\n",
            json!({"type":"event_msg","payload":{"type":kind,"turn_id":id}})
        )
    };
    let header = format!(
        "{}\n",
        json!({"type":"session_meta","payload":{"id":"parent"}})
    );
    let opened = header.clone() + &event("task_started", "a");
    for id in ["a", "b"] {
        let path = root.path().join(format!("{id}.jsonl"));
        std::fs::write(&path, &opened).unwrap();
        let before = std::fs::metadata(&path).unwrap();
        let mut reader = InputFacts::open_observation_at(
            SourceBinding {
                channel_id: 79,
                provider: ShadowProvider::Codex,
                source: source_id_for("parent", &path).unwrap(),
            },
            0,
        )
        .unwrap();
        assert_ne!(reader.poll(256 * 1024).unwrap().state, TurnState::Idle);
        let replacement =
            header.clone() + &event("task_started", id) + &event("turn_aborted", id);
        std::fs::write(&path, &replacement).unwrap();
        let after = std::fs::metadata(&path).unwrap();
        assert_eq!(before.ino(), after.ino());
        assert_eq!(
            after.len(),
            (opened.len() + event("turn_aborted", "a").len()) as u64
        );

        let result = reader.poll(256 * 1024);
        if id == "a" {
            assert_eq!(result.unwrap().state, TurnState::Idle);
            assert!(reader.events().iter().any(|event| matches!(
                event,
                Ordered::Closed { native_turn_id: Some(id), aborted: true, .. } if id == "a"
            )));
        } else {
            assert!(result.is_err() || result.is_ok_and(|fact| fact.state != TurnState::Idle));
            assert_eq!(reader.last_close_aborted(), None);
        }
    }
}
