use super::*;
use crate::services::tui_o::shadow::{ShadowProvider, SourceRange, UnitKind};
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::store::ledger::input_notices::{NoticeEntry, NoticeEvidence};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use sha2::{Digest, Sha256};

/// A growing ledger is read only past the last observation, with the answer a full replay gives;
/// a withdrawn last line, a shorter file, an in-place rewrite and a replaced file read it whole.
#[test]
fn growing_ledger_is_read_past_the_last_observation_with_the_full_answer() {
    use std::io::Write;
    let runtime = tempfile::tempdir().unwrap();
    let store = super::super::tests::enabled(runtime.path());
    let era = super::super::tests::sealed(&store, &[7]);
    drop(store.open_channel(&era, 7).unwrap().unwrap());
    let path = runtime.path().join("o_store/7/ledger.jsonl");
    let key = |name: &str| UnitKey {
        channel_id: 7,
        provider: ShadowProvider::Claude,
        native_key: name.into(),
        kind: UnitKind::Body,
    };
    let target = key("target");
    let at: chrono::DateTime<chrono::Utc> = "2026-11-03T00:00:00Z".parse().unwrap();
    let line = |entry: LedgerEntry| {
        let mut bytes = serde_json::to_vec(&ledger::LedgerLine { at, entry }).unwrap();
        bytes.push(b'\n');
        bytes
    };
    let prepared = |serial: u64, unit_key: &UnitKey, payload: &str| {
        line(LedgerEntry::Prepared {
            reply_to: None,
            serial,
            unit_key: unit_key.clone(),
            piece_index: 0,
            payload: payload.into(),
            anchor_id: 100,
            epoch: 3,
            local_retry: None,
            notice_origin: None,
        })
    };
    let append = |bytes: &[u8]| {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(bytes).unwrap();
    };
    let mut base = Vec::new();
    for serial in 0..20_000u64 {
        let unit = if serial == 10_000 {
            target.clone()
        } else {
            key(&format!("body-{serial}"))
        };
        base.extend(prepared(serial, &unit, &format!("body {serial}")));
        base.extend(line(LedgerEntry::Posted {
            serial,
            msg_id: 1_000_000 + serial,
            confirmation: None,
        }));
    }
    append(&base);
    let anchor = store.read_init(7).unwrap().unwrap().initial_anchor;
    let observe = |lines: usize, why: &str| {
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        let seen = local(runtime.path(), 7, &[(target.clone(), 0)], deadline).expect(why);
        let mut file = File::open(&path).unwrap();
        let replay = ledger::read_only(&mut file, anchor).unwrap();
        let expected = replay.latest_piece(&target, 0).map(|(s, r)| (s, r.clone()));
        let actual = seen.latest_piece(&target, 0).map(|(s, r)| (s, r.clone()));
        assert_eq!(actual, expected, "{why}");
        assert_eq!(seen.parsed_lines, lines, "{why}");
    };
    observe(40_000, "first observation");
    observe(0, "unchanged ledger");
    append(&prepared(20_000, &target, "first retry"));
    append(&line(LedgerEntry::NotFound { serial: 20_000 }));
    observe(2, "appended lines only");

    let withdrawn = prepared(20_001, &target, "withdrawn A");
    append(&withdrawn);
    observe(1, "the line that is withdrawn next");
    let len = std::fs::metadata(&path).unwrap().len();
    let cut = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    cut.set_len(len - withdrawn.len() as u64).unwrap();
    drop(cut);
    let replacement = prepared(20_001, &target, "withdrawn B");
    assert_eq!(replacement.len(), withdrawn.len());
    append(&replacement);
    append(&line(LedgerEntry::NotFound { serial: 20_001 }));
    observe(40_004, "a withdrawn last line");

    let shorter = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    shorter.set_len(base.len() as u64).unwrap();
    drop(shorter);
    observe(40_000, "a shorter file");

    let mut rewritten = std::fs::read(&path).unwrap();
    let (from, to) = (b"body 10000", b"body 1000X");
    let at = rewritten
        .windows(from.len())
        .position(|w| w == from)
        .unwrap();
    rewritten[at..at + to.len()].copy_from_slice(to);
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, &rewritten).unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(modified + std::time::Duration::from_secs(1))
        .unwrap();
    drop(file);
    observe(40_000, "an in-place rewrite of equal length");

    let copy = path.with_extension("copy");
    std::fs::write(&copy, &base).unwrap();
    std::fs::rename(&copy, &path).unwrap();
    observe(40_000, "a replaced file");
}
