use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;

fn json(value: serde_json::Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&value).unwrap();
    bytes.push(b'\n');
    bytes
}

fn prompt(id: &str) -> Vec<u8> {
    json(serde_json::json!({"type":"user","uuid":id,"message":{"content":"한글"}}))
}

fn scan(body: &[u8]) -> (tempfile::TempDir, SourceId, Lineage) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("parent.jsonl");
    std::fs::write(&path, body).unwrap();
    let source = source_id_for("parent", &path).unwrap();
    let lineage = sync(None, ShadowProvider::Claude, &source, body.len() as u64).unwrap();
    (root, source, lineage)
}

fn row(id: &str) -> RowIds {
    RowIds::of(ShadowProvider::Claude, &prompt(id)).unwrap()
}

#[test]
fn every_byte_split_preserves_offsets_and_never_promotes_an_incomplete_tail() {
    let first = prompt("first");
    let second = prompt("second");
    let tail = prompt("tail");
    let body = [
        first.as_slice(),
        b" \nnot json\n\n",
        second.as_slice(),
        &tail[..tail.len() - 1],
    ]
    .concat();
    let (_root, source, full) = scan(&body);
    assert_eq!(full.class(&row("tail")), Class::New);
    let second_start = (first.len() + b" \nnot json\n\n".len()) as u64;
    assert_eq!(
        full.class_from(&row("second"), second_start),
        Class::Inherited
    );
    assert_eq!(
        full.class_from(&row("second"), second_start + 1),
        Class::New
    );
    for split in 0..=body.len() {
        let head = sync(None, ShadowProvider::Claude, &source, split as u64).unwrap();
        let incremented = sync(
            Some(head),
            ShadowProvider::Claude,
            &source,
            body.len() as u64,
        )
        .unwrap();
        assert_eq!(incremented.ids, full.ids, "byte split {split}");
        assert_eq!(incremented.tail, full.tail, "byte split {split}");
        assert_eq!(incremented.through, full.through);
    }
}
