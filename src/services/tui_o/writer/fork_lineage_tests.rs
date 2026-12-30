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
    let lineage = sync(
        None,
        ShadowProvider::Claude,
        &source,
        body.len() as u64,
        &hex::encode(Sha256::digest(body)),
        &[],
    )
    .unwrap();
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
        let head = sync(
            None,
            ShadowProvider::Claude,
            &source,
            split as u64,
            &hex::encode(Sha256::digest(&body[..split])),
            &[],
        )
        .unwrap();
        let incremented = sync(
            Some(head),
            ShadowProvider::Claude,
            &source,
            body.len() as u64,
            &hex::encode(Sha256::digest(&body)),
            &[],
        )
        .unwrap();
        assert_eq!(incremented.ids, full.ids, "byte split {split}");
        assert_eq!(incremented.tail, full.tail, "byte split {split}");
        assert_eq!(incremented.through, full.through);
    }
}

#[tokio::test]
async fn verified_parent_reads_only_growth_and_rebuilds_changed_history() {
    use crate::services::codex::source_io::Watch;
    use crate::services::tui_o::writer::test_support::{FakeBindings, Harness};
    use std::io::Write;

    let harness = Harness::new();
    let mut store = harness.channel();
    let mut sources = super::super::Sources::new(
        harness.channel_id,
        ShadowProvider::Claude,
        std::sync::Arc::new(FakeBindings::new()),
    );
    let mut check = async |source: &SourceId, bytes: &[u8]| {
        let hash = hex::encode(Sha256::digest(bytes));
        let watch = Watch::start(&source.path);
        let read = sources
            .read_lineage(
                &mut store,
                source,
                (bytes.len() as u64, hash, vec![1]),
                false,
            )
            .await
            .unwrap();
        let std::task::Poll::Ready(true) = read else {
            panic!("parent was not verified");
        };
        let history = &sources.lineage[&super::super::source_key(source)];
        (
            ["first", "added", "other"].map(|id| history.class(&row(id))),
            watch.stats().read_bytes,
        )
    };
    let path = harness._runtime.path().join("parent.jsonl");
    let mut body = [vec![b'\n'], prompt("first"), vec![b'\n'; 32768]].concat();
    std::fs::write(&path, &body).unwrap();
    let parent = source_id_for("parent", &path).unwrap();
    let (_, read) = check(&parent, &body).await;
    assert!(read >= body.len() as u64);
    let (held, read) = check(&parent, &body).await;
    assert_eq!(held[0], Class::Inherited);
    assert_eq!(read, 0);
    let added = prompt("added");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&added)
        .unwrap();
    body.extend_from_slice(&added);
    let (held, read) = check(&parent, &body).await;
    assert_eq!(held[1], Class::Inherited);
    assert!((added.len() as u64..=added.len() as u64 + 8192).contains(&read));
    body[1..1 + prompt("other").len()].copy_from_slice(&prompt("other"));
    std::fs::write(&path, &body).unwrap();
    let (held, read) = check(&parent, &body).await;
    assert!(read >= body.len() as u64);
    assert_eq!(held[0], Class::New);
    assert_eq!(held[2], Class::Inherited);
    body.truncate(body.len() - added.len());
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(body.len() as u64)
        .unwrap();
    let (held, read) = check(&parent, &body).await;
    assert!(read >= body.len() as u64);
    assert_eq!(held[1], Class::New);
    let next = path.with_extension("next");
    std::fs::write(&next, &body).unwrap();
    std::fs::rename(next, &path).unwrap();
    let replacement = source_id_for("parent", &path).unwrap();
    assert_ne!(replacement.ino, parent.ino);
    let (held, read) = check(&replacement, &body).await;
    assert!(read >= body.len() as u64);
    assert_eq!(held[2], Class::Inherited);
}
