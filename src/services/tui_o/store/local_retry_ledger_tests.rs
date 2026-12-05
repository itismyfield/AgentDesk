use super::*;
use crate::services::tui_o::shadow::{ShadowProvider, UnitKind};
use crate::services::tui_o::writer::local_retry;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

// Count only deallocations from the thread dropping an owned exclusion index.
thread_local! {
    static FREED_BYTES: Cell<Option<usize>> = const { Cell::new(None) };
}

struct MeasuringAllocator;

#[global_allocator]
static ALLOCATOR: MeasuringAllocator = MeasuringAllocator;

// SAFETY: All allocations, reallocations and frees use the same system allocator and layouts.
unsafe impl GlobalAlloc for MeasuringAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = FREED_BYTES.try_with(|bytes| {
            if let Some(total) = bytes.get() {
                bytes.set(Some(total.saturating_add(layout.size())));
            }
        });
        unsafe { System.dealloc(ptr, layout) }
    }
}

fn exclusion_storage_bytes(index: impl Sized) -> usize {
    let inline = size_of_val(&index);
    FREED_BYTES.set(Some(0));
    drop(index);
    inline + FREED_BYTES.take().unwrap()
}

fn prepared(serial: u64, mark: Option<LocalRetryMark>) -> LedgerEntry {
    LedgerEntry::Prepared {
        reply_to: None,
        notice_origin: None,
        serial,
        unit_key: UnitKey {
            channel_id: 7,
            provider: ShadowProvider::Claude,
            native_key: "root".into(),
            kind: UnitKind::Body,
        },
        piece_index: 0,
        payload: "원장 본문 ```x```".into(),
        anchor_id: 100,
        epoch: 1,
        local_retry: mark,
    }
}

#[test]
fn local_retry_reducer_rejects_duplicate_mismatched_or_ineligible_children() {
    let at = Utc::now();
    let mut root = LedgerState::default();
    // The default ledger's anchor is zero.
    let zero_anchor = |mut entry: LedgerEntry| {
        if let LedgerEntry::Prepared { anchor_id, .. } = &mut entry {
            *anchor_id = 0;
        }
        entry
    };
    root.apply(at, zero_anchor(prepared(0, Some(LocalRetryMark::Budget))));
    let outcomes = [
        LedgerEntry::NotFound { serial: 0 },
        LedgerEntry::Unresolved {
            serial: 0,
            reason: "err".into(),
        },
        LedgerEntry::Ambiguous {
            serial: 0,
            candidates: vec![1, 2],
        },
        LedgerEntry::NotSent { serial: 0 },
        LedgerEntry::Rejected {
            serial: 0,
            status: 403,
        },
        LedgerEntry::Posted {
            serial: 0,
            msg_id: 1,
            confirmation: None,
        },
    ];
    for outcome in outcomes {
        let eligible = matches!(outcome, LedgerEntry::NotFound { .. });
        let mut state = root.clone();
        state.apply(at, outcome);
        let mut child = zero_anchor(prepared(
            1,
            Some(LocalRetryMark::Attempt { root_serial: 0 }),
        ));
        if let LedgerEntry::Prepared { anchor_id, .. } = &mut child {
            *anchor_id = state.anchor();
        }
        state.apply(at, child);
        assert_eq!(state.violation().is_none(), eligible);
        if eligible {
            assert!(local_retry::pending(&state).is_none());
            state.apply(at, LedgerEntry::NotFound { serial: 1 });
            state.apply(
                at,
                zero_anchor(prepared(
                    2,
                    Some(LocalRetryMark::Attempt { root_serial: 0 }),
                )),
            );
            assert!(state.violation().is_some(), "a second child is never valid");
        }
    }
    for mismatch in 0..6 {
        let mut state = root.clone();
        state.apply(at, LedgerEntry::NotFound { serial: 0 });
        let mut child = zero_anchor(prepared(
            1,
            Some(LocalRetryMark::Attempt { root_serial: 0 }),
        ));
        if let LedgerEntry::Prepared {
            unit_key,
            piece_index,
            payload,
            local_retry,
            ..
        } = &mut child
        {
            match mismatch {
                0 => payload.push('!'),
                1 => unit_key.native_key.push('!'),
                2 => *piece_index = 1,
                3 => *local_retry = Some(LocalRetryMark::Attempt { root_serial: 9 }),
                4 => *local_retry = Some(LocalRetryMark::Attempt { root_serial: 1 }),
                _ => {
                    let mut unmarked = LedgerState::default();
                    unmarked.apply(at, zero_anchor(prepared(0, None)));
                    unmarked.apply(at, LedgerEntry::NotFound { serial: 0 });
                    state = unmarked;
                }
            }
        }
        state.apply(at, child);
        assert!(state.violation().is_some(), "mismatch {mismatch}");
    }
}

#[test]
fn disk_replay_preserves_retry_identity_and_the_next_open_body() {
    let ledger = tempfile::NamedTempFile::new().unwrap();
    let (mut settled, mut open) = (prepared(0, None), prepared(3, None));
    let body = "줄바꿈\n\"인용\"";
    if let LedgerEntry::Prepared { payload, .. } = &mut settled {
        *payload = "\u{2003}\t\n".into();
    }
    if let LedgerEntry::Prepared { payload, .. } = &mut open {
        *payload = body.into();
    }
    let entries = [
        settled,
        LedgerEntry::Posted {
            serial: 0,
            msg_id: 100,
            confirmation: None,
        },
        prepared(1, Some(LocalRetryMark::Budget)),
        LedgerEntry::NotFound { serial: 1 },
        prepared(2, Some(LocalRetryMark::Attempt { root_serial: 1 })),
        LedgerEntry::Posted {
            serial: 2,
            msg_id: 101,
            confirmation: None,
        },
        open,
    ];
    for mut entry in entries {
        // Begin at 99 and prepare each next piece against the last durable message id.
        if let LedgerEntry::Prepared {
            serial, anchor_id, ..
        } = &mut entry
        {
            *anchor_id = match *serial {
                0 => 99,
                3 => 101,
                _ => 100,
            };
        }
        append(ledger.path(), Utc::now(), &entry).unwrap();
    }
    let state = recover(ledger.path(), 99).unwrap();
    assert_eq!(state.violation(), None);
    assert!(!state.piece(0).unwrap().has_nonblank_payload());
    assert!(state.piece(2).unwrap().has_nonblank_payload());
    assert_eq!(state.unresolved().unwrap().1.payload, body);
    assert_eq!(state, read_only(&mut ledger.reopen().unwrap(), 99).unwrap());
}

#[test]
fn local_retry_selection_reads_only_budget_roots_of_a_long_ledger() {
    let at = Utc::now();
    let mut state = LedgerState::default();
    let mut add = |serial: u64, mark: Option<LocalRetryMark>, end: LedgerEntry| {
        let mut entry = prepared(serial, mark);
        if let LedgerEntry::Prepared {
            anchor_id,
            unit_key,
            ..
        } = &mut entry
        {
            *anchor_id = 0;
            unit_key.native_key = format!("unit-{serial}");
        }
        state.apply(at, entry);
        state.apply(at, end);
    };
    for serial in 0..2_000 {
        add(serial, None, LedgerEntry::NotFound { serial });
    }
    let reason = "unresolved".to_string();
    let unresolved = LedgerEntry::Unresolved {
        serial: 2_000,
        reason,
    };
    add(2_000, Some(LocalRetryMark::Budget), unresolved);
    add(
        2_001,
        Some(LocalRetryMark::Budget),
        LedgerEntry::NotFound { serial: 2_001 },
    );
    assert!(state.violation().is_none(), "{:?}", state.violation());

    super::PIECE_READS.with(|reads| reads.set(0));
    let root = local_retry::pending(&state).expect("the one retryable root");
    assert_eq!(root.root_serial, 2_001);
    let reads = super::PIECE_READS.with(std::cell::Cell::get);
    assert!(
        reads <= 4,
        "only budget roots are read, not every serial: {reads}"
    );
}

#[test]
fn exclusion_key_storage_preserves_replay() {
    use crate::services::tui_o::repost::{admission::posted_receipts, identity::PieceKey};
    use ShadowProvider::{Claude, Codex};
    use UnitKind::{Body, Tool, ToolImage, ToolResult};
    use std::hash::{DefaultHasher, Hash, Hasher};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.jsonl");
    File::create(&path).unwrap();
    let at = Utc::now();
    let key = |channel_id, provider, kind, native_key: &str| UnitKey {
        channel_id,
        provider,
        native_key: native_key.into(),
        kind,
    };
    let card = key(7, Claude, Tool, "shared");
    let other_channel = key(8, Claude, Tool, "shared");
    let other_provider = key(7, Codex, Tool, "shared");

    let mut legacy = BTreeMap::new();
    let mut exclude = |unit_key: UnitKey, reason: &str| {
        legacy.insert(unit_key.clone(), reason.to_owned());
        let entry = LedgerEntry::Excluded {
            unit_key,
            reason: reason.into(),
        };
        append(&path, at, &entry).unwrap();
    };
    exclude(card.clone(), "tool_call_panel");
    exclude(other_channel.clone(), "tool_call_panel");
    exclude(other_provider.clone(), "tool_call_switch");
    exclude(key(7, Claude, Body, "shared"), "body_excluded");
    exclude(key(7, Claude, ToolResult, "shared"), "tool_result_panel");
    exclude(key(7, Claude, Tool, "shared#turn"), "turn_summary_open");
    exclude(
        key(7, Claude, ToolImage, "image:current"),
        "image_attempted",
    );
    exclude(
        key(7, Claude, ToolImage, "img:turn:legacy"),
        "image_attempted",
    );
    // Exercise a populated group while retaining the sparse groups for key separation.
    for index in 0..512 {
        exclude(
            key(7, Claude, Body, &format!("body-{index:03}")),
            "body_excluded",
        );
    }
    exclude(card.clone(), "tool_call_card");

    let posted_key = key(8, Claude, Body, "shared");
    let mut prepare = prepared(0, None);
    if let LedgerEntry::Prepared { unit_key, .. } = &mut prepare {
        *unit_key = posted_key.clone();
    }
    append(&path, at, &prepare).unwrap();
    let posted = LedgerEntry::Posted {
        serial: 0,
        msg_id: 101,
        confirmation: None,
    };
    append(&path, at, &posted).unwrap();

    let replay = recover(&path, 100).unwrap();
    assert_eq!(replay.violation(), None);
    for (key, reason) in &legacy {
        assert_eq!(replay.excluded(key), Some(reason.as_str()), "{key:?}");
    }
    assert_eq!(replay.excluded(&posted_key), None);
    assert_eq!(replay.card_tool_keys(), BTreeSet::from([card]));
    assert_eq!(
        replay.non_card_tool_keys(),
        BTreeSet::from([other_channel, other_provider])
    );
    assert_eq!(
        replay.summary_turn_marks(),
        BTreeSet::from(["shared#turn".into()])
    );
    assert_eq!(
        replay.tool_result_keys(),
        HashSet::from(["shared".to_owned()])
    );
    assert!(replay.image_attempted("current"));
    assert!(replay.image_attempted("legacy"));
    assert!(!replay.image_attempted("shared"));
    let legacy_disposed = legacy
        .keys()
        .chain([&posted_key])
        .filter(|key| matches!(key.kind, Body | Tool))
        .map(|key| {
            let mut hash = DefaultHasher::new();
            key.hash(&mut hash);
            hash.finish()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(replay.disposed_unit_hashes(), legacy_disposed);
    assert_eq!(replay.anchor(), 101);
    assert_eq!(
        replay.disposition(&posted_key, 0),
        PieceDisposition::Settled
    );
    let receipt = PieceKey::new(posted_key, 0).unwrap();
    let admitted = BTreeSet::from([receipt.clone()]);
    assert_eq!(
        posted_receipts([replay.piece(0).unwrap()], &admitted),
        vec![(receipt, 101)]
    );

    let legacy_bytes = exclusion_storage_bytes(legacy);
    let grouped_bytes = exclusion_storage_bytes(replay.excluded);
    println!("exclusion index: {legacy_bytes} B flat, {grouped_bytes} B grouped");
    assert!(
        grouped_bytes < legacy_bytes,
        "exclusion keys: {legacy_bytes} B flat, {grouped_bytes} B grouped"
    );
}
