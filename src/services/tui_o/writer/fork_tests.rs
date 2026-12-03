use super::switch_tests::{link, spool};
use super::*;
use crate::services::tui_o::store::StoreError;
use crate::services::tui_o::store::rotation::{Boundary, Rotation};
use crate::services::tui_o::store::spool::{SpoolFrame, source_key};

fn line(value: serde_json::Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

/// A native user prompt: a row identity without any posted unit.
fn prompt(uuid: &str, text: &str) -> Vec<u8> {
    line(serde_json::json!({"type": "user", "uuid": uuid, "message": {"content": text}}))
}

/// A user row of error tool results, each sealed as its own internal unit.
fn results(uuid: &str, results: &[(&str, &str)]) -> Vec<u8> {
    let item = |(id, text): &(&str, &str)| serde_json::json!({"type": "tool_result", "tool_use_id": id, "is_error": true, "content": text});
    let content: Vec<_> = results.iter().map(item).collect();
    line(serde_json::json!({"type": "user", "uuid": uuid,
        "timestamp": Utc::now().to_rfc3339(), "message": {"content": content}}))
}

/// An assistant row the identity rules cannot place.
fn blocked(uuid: &str) -> Vec<u8> {
    line(
        serde_json::json!({"type": "assistant", "uuid": uuid, "apiBlockIndex": 0,
        "timestamp": Utc::now().to_rfc3339(), "message": {"id": uuid,
        "content": [{"type": "text", "text": "a"}, {"type": "image"}]}}),
    )
}

fn fork(seq: u64, old: &SourceId, new: &SourceId) -> BindingEvent {
    rotate(seq, old, new, BindingCause::Fork)
}

fn boundary(harness: &Harness, source: &SourceId) -> Boundary {
    let rotation = harness.channel().rotation().unwrap();
    rotation.link(source).unwrap().boundary.clone()
}

/// Same bytes at the parent's path under a new inode.
fn replace(path: &Path) {
    let swap = path.with_extension("swap");
    std::fs::write(&swap, std::fs::read(path).unwrap()).unwrap();
    std::fs::rename(&swap, path).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_fork_decides_the_same_whether_or_not_the_writer_restarts_after_its_retired_parent_is_replaced()
 {
    for (tag, restart) in [("[N4:recheck:live]", false), ("[N4:recheck:restart]", true)] {
        let (harness, a_path, a, bindings) = started(&row("m0", "before the switch"));
        let (mut stop, mut task) =
            spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        let new = row_at("n1", "fork new", Utc::now());
        let (head, rest) = new.split_at(new.len() / 2);
        let forked = [row_at("m0", "before the switch", Utc::now()), head.to_vec()].concat();
        let (b_path, b) = transcript(&a_path, "b.jsonl", "s2", &forked);
        bindings.commit(fork(2, &a, &b));
        polls(15).await;
        assert!(
            retired(&harness, &a),
            "{tag} the parent retires on the fork's evidence"
        );
        assert_eq!(
            boundary(&harness, &b),
            Boundary::Undecided,
            "{tag} undecided"
        );
        replace(&a_path);
        if restart {
            halt(stop, task).await;
            (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
            polls(3).await;
        }
        append(&b_path, rest);
        polls(3).await;
        assert!(harness.port.posts().is_empty(), "{tag} posts");
        let pending = WriterAlarm::BoundaryPending { source: b.clone() };
        assert_eq!(harness.alarms.taken(), [pending], "{tag} alarm");
        let held = matches!(boundary(&harness, &b), Boundary::Pending { .. });
        assert!(held, "{tag} pending");
        halt(stop, task).await;
    }
}
