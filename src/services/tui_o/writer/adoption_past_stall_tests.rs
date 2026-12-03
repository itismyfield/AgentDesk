use super::*;

fn past_stall_refused(channel: &Channel, snapshot: &Snapshot, detail: &str) -> Refused {
    channel.legacy.tail.store(true, Ordering::Release);
    let refused = snapshot
        .recheck_past_stall(&channel.legacy, &channel.log, channel.channel)
        .expect_err("a past-stall recheck keeps source and binding safety checks");
    let actual = refused.to_string();
    assert!(actual.contains(detail), "expected {detail}, got {actual}");
    refused
}

fn replace_source(path: &Path) {
    use std::os::unix::fs::MetadataExt;
    let before = std::fs::metadata(path).unwrap();
    let bytes = std::fs::read(path).unwrap();
    let replacement = path.with_extension("replacement");
    std::fs::write(&replacement, &bytes).unwrap();
    std::fs::rename(replacement, path).unwrap();
    let after = std::fs::metadata(path).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert_ne!((before.dev(), before.ino()), (after.dev(), after.ino()));
}

#[test]
fn a_past_stall_recheck_refuses_current_source_replacement() {
    let channel = Channel::new(67371005);
    let snapshot = channel.pin().unwrap();
    replace_source(&channel.source.path);
    past_stall_refused(&channel, &snapshot, "was replaced");
}
