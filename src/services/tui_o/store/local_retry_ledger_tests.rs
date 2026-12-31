use super::*;
use crate::services::tui_o::shadow::{ShadowProvider, UnitKind};
use crate::services::tui_o::writer::local_retry;

fn prepared(serial: u64, mark: Option<LocalRetryMark>) -> LedgerEntry {
    LedgerEntry::Prepared {
        tool_card_members: Vec::new(),
        reply_to: None,
        summary: None,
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
        nonce: None,
        local_retry: mark,
    }
}

#[test]
fn local_retry_reducer_rejects_duplicate_mismatched_or_ineligible_children() {
    let at = Utc::now();
    let mut root = LedgerState::default();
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
        LedgerEntry::NotSent {
            serial: 0,
            retry_at: None,
        },
        LedgerEntry::Rejected {
            serial: 0,
            status: 403,
        },
        LedgerEntry::Posted {
            serial: 0,
            msg_id: 1,
            tool_card_members: Vec::new(),
            confirmation: None,
            settled_coord: None,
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
            tool_card_members: Vec::new(),
            confirmation: None,
            settled_coord: None,
        },
        prepared(1, Some(LocalRetryMark::Budget)),
        LedgerEntry::NotFound { serial: 1 },
        prepared(2, Some(LocalRetryMark::Attempt { root_serial: 1 })),
        LedgerEntry::Posted {
            serial: 2,
            msg_id: 101,
            tool_card_members: Vec::new(),
            confirmation: None,
            settled_coord: None,
        },
        open,
    ];
    for mut entry in entries {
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

fn imported_retry(serial: u64) -> [LedgerEntry; 5] {
    use crate::services::tui_o::shadow::SourceRange;
    use input_notices::{
        MigrationHistory, MigrationSnapshot, MigrationSource, NoticeEntry, NoticeEvidence,
    };

    let mut start = prepared(serial, Some(LocalRetryMark::Budget));
    let LedgerEntry::Prepared {
        unit_key,
        payload,
        notice_origin,
        ..
    } = &mut start
    else {
        unreachable!();
    };
    unit_key.kind = UnitKind::InputNotice;
    let input_key = unit_key.clone();
    let raw_record =
        br#"{"type":"user","uuid":"root","message":{"role":"user","content":"same"}}"#.to_vec();
    let record = SourceRange {
        source: SourceId {
            session_id: "native".into(),
            path: "transcript.jsonl".into(),
            dev: 1,
            ino: 2,
        },
        start: 0,
        end: raw_record.len() as u64 + 1,
    };
    *notice_origin = Some(Box::new(NoticeOrigin {
        record: record.clone(),
        logical_session: "pane".into(),
        binding_seq: 1,
        execution_nonce: "original".into(),
    }));
    let snapshot = MigrationSnapshot {
        sources: vec![MigrationSource {
            source: record.source.clone(),
            lower: 0,
            upper: record.end,
            prefix_hash: "0".repeat(64),
        }],
        binding_checkpoint: 1,
        history: MigrationHistory::Fixed {
            lower: 10,
            upper: 90,
        },
    };
    let evidence = Box::new(NoticeEvidence {
        record,
        raw_record,
        prompt: Some("same".into()),
        prompt_sha256: Some(hex::encode(Sha256::digest(b"same"))),
        unit_key: Some(input_key.clone()),
        payload: Some(payload.clone()),
        origin: notice_origin.clone(),
    });
    let notice = |entry| LedgerEntry::InputNotice {
        entry: Box::new(entry),
    };
    [
        notice(NoticeEntry::MigrationStarted { snapshot }),
        notice(NoticeEntry::Materialized { evidence }),
        start,
        LedgerEntry::NotFound { serial },
        notice(NoticeEntry::LegacyImported {
            input_key,
            msg_id: 40,
        }),
    ]
}

#[test]
fn local_retry_selection_reads_only_budget_roots_of_a_long_ledger() {
    use LedgerEntry::{Ambiguous, Excluded, NotFound, Posted, Rejected, Unresolved};
    use LocalRetryMark::{Attempt, Budget};

    let at = Utc::now();
    let mut ledger = tempfile::NamedTempFile::new().unwrap();
    let mut state = LedgerState::default();
    let mut add = |state: &mut LedgerState, mut entry: LedgerEntry| {
        if let LedgerEntry::Prepared { anchor_id, .. } = &mut entry {
            *anchor_id = state.anchor();
        }
        ledger.write_all(&line(at, &entry).unwrap()).unwrap();
        state.apply(at, entry);
    };
    let distinct = |serial, mark| {
        let mut entry = prepared(serial, mark);
        if let LedgerEntry::Prepared { unit_key, .. } = &mut entry {
            unit_key.native_key = format!("unit-{serial}");
        }
        entry
    };
    let posted = |serial| Posted {
        serial,
        msg_id: serial + 1,
        tool_card_members: Vec::new(),
        confirmation: None,
        settled_coord: None,
    };
    let check = |state: &LedgerState, expected: Option<u64>| {
        assert_eq!(state.violation(), None);
        PIECE_READS.with(|reads| reads.set(0));
        assert_eq!(
            local_retry::pending(state).map(|root| root.root_serial),
            expected
        );
        assert_eq!(
            PIECE_READS.with(std::cell::Cell::get),
            usize::from(expected.is_some())
        );
    };

    for serial in 0..2_000 {
        add(&mut state, distinct(serial, None));
        add(&mut state, NotFound { serial });
    }
    for serial in 2_000..4_000 {
        add(&mut state, distinct(serial, Some(Budget)));
        add(&mut state, posted(serial));
    }
    for end in [
        Rejected {
            serial: 4_000,
            status: 403,
        },
        Rejected {
            serial: 4_001,
            status: 400,
        },
        Ambiguous {
            serial: 4_002,
            candidates: vec![1, 2],
        },
        Unresolved {
            serial: 4_003,
            reason: "unresolved".into(),
        },
    ] {
        let serial = state.next_serial();
        add(&mut state, distinct(serial, Some(Budget)));
        add(&mut state, NotFound { serial });
        add(&mut state, end);
    }
    for entry in [
        prepared(4_004, Some(Budget)),
        NotFound { serial: 4_004 },
        prepared(4_005, Some(Attempt { root_serial: 4_004 })),
        posted(4_005),
        NotFound { serial: 4_004 },
        distinct(4_006, Some(Budget)),
        NotFound { serial: 4_006 },
    ] {
        add(&mut state, entry);
    }
    let unit_key = state.piece(4_006).unwrap().unit_key.clone();
    add(
        &mut state,
        Excluded {
            unit_key,
            reason: "excluded".into(),
            settled_coord: None,
        },
    );
    for entry in imported_retry(4_007) {
        add(&mut state, entry);
    }
    check(&state, None);
    for serial in [4_008, 4_009] {
        add(&mut state, distinct(serial, Some(Budget)));
        add(&mut state, NotFound { serial });
        check(&state, Some(4_008));
    }
    let replay = read_only(&mut ledger.reopen().unwrap(), 0).unwrap();
    assert_eq!(replay, state);
    assert_eq!(replay.budget_roots(0).collect::<Vec<_>>(), [4_008, 4_009]);
    check(&replay, Some(4_008));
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
            settled_coord: None,
        };
        append(&path, at, &entry).unwrap();
    };
    exclude(card.clone(), "tool_call_panel");
    exclude(other_channel.clone(), "tool_call_panel");
    exclude(other_provider.clone(), "tool_call_switch");
    exclude(key(7, Claude, Body, "shared"), "body_excluded");
    exclude(key(7, Claude, ToolResult, "shared"), "tool_result_panel");
    let results = [
        (
            "toolu_0123456789abcdefABCDEF01",
            "toolu_0123456789abcdefABCDEF02",
            "normal_tool_result",
        ),
        (
            "toolu_0123456789abcdefABCDEF0",
            "toolu_0123456789abcdefABCDEF010",
            "short",
        ),
        (
            "toolu_0123456789abcdefABCDEF0-",
            "toolu_0123456789abcdefABCDEF0_",
            "punctuation",
        ),
        (
            "repl_01234567-89ab-cdef-0123-456789abcdef",
            "repl_01234567-89ab-cdef-0123-456789abcdee",
            "tool_result_internal",
        ),
        (
            "01234567-89ab-cdef-0123-456789abcdef",
            "01234567-89ab-cdef-0123-456789ABCDEF",
            "plain",
        ),
        (
            "repl_01234567-89Ab-cdef-0123-456789abcdef",
            "repl_01234567-89AB-cdef-0123-456789abcdef",
            "mixed",
        ),
        ("call_같은앞부분1", "call_같은앞부분2", "미지의 사유"),
        ("", " ", "empty"),
    ];
    for (native, _, reason) in results {
        exclude(key(7, Claude, ToolResult, native), reason);
    }
    exclude(key(7, Claude, Tool, "shared#turn"), "turn_summary_open");
    exclude(
        key(7, Claude, ToolImage, "image:current"),
        "image_attempted",
    );
    exclude(
        key(7, Claude, ToolImage, "img:turn:legacy"),
        "image_attempted",
    );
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
        tool_card_members: Vec::new(),
        confirmation: None,
        settled_coord: None,
    };
    append(&path, at, &posted).unwrap();
    for serial in 1..=3 {
        if let LedgerEntry::Prepared {
            serial: id,
            piece_index,
            anchor_id,
            ..
        } = &mut prepare
        {
            *id = serial;
            *piece_index = 1;
            *anchor_id = 101;
        }
        append(&path, at, &prepare).unwrap();
        if serial == 1 {
            append(
                &path,
                at,
                &LedgerEntry::Rejected {
                    serial,
                    status: 403,
                },
            )
            .unwrap();
            append(
                &path,
                at,
                &LedgerEntry::OperatorResume {
                    rejected_serial: serial,
                    approval_id: uuid::Uuid::new_v4(),
                    operator: "operator".into(),
                    reason: "restored".into(),
                    at,
                },
            )
            .unwrap();
        } else {
            append(
                &path,
                at,
                &LedgerEntry::NotSent {
                    serial,
                    retry_at: Some(at),
                },
            )
            .unwrap();
        }
    }

    let mut replay = recover(&path, 100).unwrap();
    assert_eq!(replay.violation(), None);
    assert_eq!(replay.latest_piece(&posted_key, 0).unwrap().0, 0);
    assert_eq!(replay.latest_piece(&posted_key, 1).unwrap().0, 3);
    assert_eq!(replay.unsent_original(&posted_key, 1).unwrap().0, 3);
    assert_eq!(
        replay.disposition(&posted_key, 1),
        PieceDisposition::Authorized { rejected_serial: 1 }
    );
    assert!(replay.latest_piece(&posted_key, 2).is_none());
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
    let disposed = |ledger: &LedgerState| {
        use crate::services::tui_o::shadow::UnitKeyRef;
        let calls = ledger.card_snapshot();
        ledger
            .summary_text_and_piece_hashes()
            .chain(calls.iter().flat_map(|(&scope, entries)| {
                entries
                    .iter()
                    .filter(|(_, excluded)| *excluded)
                    .map(move |(key, _)| UnitKeyRef::from(&key.unit(scope)).unit_hash())
            }))
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(disposed(&replay), legacy_disposed);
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

    let committed = replay.committed_tool_results(7, Claude);
    assert!(committed.contains("shared"));
    for (native, missing, _) in results {
        assert!(committed.contains(native));
        assert!(!committed.contains(missing));
        assert_eq!(replay.excluded(&key(7, Claude, ToolResult, missing)), None);
    }
    assert!(!replay.committed_tool_results(7, Codex).contains("shared"));
    assert!(!replay.committed_tool_results(8, Claude).contains("shared"));
    let (original, next, _) = results[0];
    for call in ["shared", "later", original, next] {
        let result = key(7, Claude, ToolResult, call);
        let entry = LedgerEntry::Excluded {
            unit_key: result.clone(),
            reason: "tool_result_internal".into(),
            settled_coord: None,
        };
        append(&path, at, &entry).unwrap();
        replay.apply(at, entry);
        assert_eq!(replay.excluded(&result), Some("tool_result_internal"));
    }
    assert!(!committed.contains("later"));
    assert!(!committed.contains(next));
    let reopened = recover(&path, 100).unwrap();
    let updated = reopened.committed_tool_results(7, Claude);
    assert!(updated.contains("later"));
    assert!(updated.contains(next));
    assert_eq!(reopened, replay);

    use tool_cards::{CardEntry, Row, ToolMeta, card_key};
    let calls = ["before", "after", "legacy"].map(|name| key(7, Claude, Tool, name));
    let exclude = |unit_key, reason: &str| LedgerEntry::Excluded {
        unit_key,
        reason: reason.into(),
        settled_coord: None,
    };
    let close = |members: &[UnitKey]| CardEntry::Closed {
        rows: members
            .iter()
            .map(|call| Row {
                key: call.clone(),
                meta: ToolMeta::default(),
                status: '?',
            })
            .collect(),
    };
    let mut replay = reopened;
    let mut record = |entry| {
        append(&path, at, &entry).unwrap();
        replay.apply(at, entry);
    };
    for entry in [
        exclude(calls[0].clone(), "tool_call_card"),
        close(&calls[..2]).into(),
        exclude(calls[1].clone(), "tool_call_card"),
        exclude(card_key(&calls[1]), "tool_card_empty"),
        exclude(calls[2].clone(), "tool_call_card"),
        exclude(card_key(&calls[2]), "tool_card_empty"),
    ] {
        record(entry);
    }
    let pairs = [
        (
            "msg_0123456789abcdefABCDEF02:1",
            "msg_0123456789abcdefABCDEF02:11",
        ),
        (
            "msg_0123456789abcdefABCDEF01:65535",
            "msg_0123456789abcdefABCDEF01:65536",
        ),
        (
            "msg_0123456789abcdefABCDEF0:0",
            "msg_0123456789abcdefABCDEF010:0",
        ),
        (
            "01234567-89ab-cdef-0123-456789abcdef",
            "01234567-89ab-cdef-0123-456789ABCDEF",
        ),
        ("ctc_같은앞부분1", "ctc_같은앞부분11"),
        (
            "msg_0123456789abcdefABCDEF01:1",
            "msg_0123456789abcdefABCDEF01:01",
        ),
    ];
    let left = pairs.map(|(name, _)| key(8, Claude, Tool, name));
    let right = pairs.map(|(_, name)| key(8, Codex, Tool, name));
    for members in [&right, &left] {
        record(close(members).into());
        for call in members {
            record(exclude(call.clone(), "tool_call_card"));
        }
        record(exclude(
            card_key(members.last().unwrap()),
            "tool_card_empty",
        ));
    }
    let reopened = recover(&path, 100).unwrap();
    assert_eq!(reopened.violation(), None);
    assert_eq!(reopened, replay);
    let disposed = disposed(&reopened);
    for call in calls.iter().chain(&left).chain(&right) {
        assert_eq!(reopened.excluded(call), Some("tool_call_card"));
        let mut hash = DefaultHasher::new();
        call.hash(&mut hash);
        assert!(disposed.contains(&hash.finish()));
    }
    for (a, b) in pairs {
        assert_eq!(reopened.excluded(&key(8, Claude, Tool, b)), None);
        assert_eq!(reopened.excluded(&key(8, Codex, Tool, a)), None);
        assert_eq!(reopened.excluded(&key(7, Claude, Tool, a)), None);
    }
    let expected = [&calls[..2], &calls[2..], &left[..], &right[..]];
    let mut cards = reopened.tool_cards();
    for members in expected {
        let (key, group) = cards.next().unwrap();
        assert_eq!(key, card_key(members.last().unwrap()));
        assert!(reopened.tool_card_released(&key));
        let restored = group
            .members(prefix(&key))
            .map(|(scope, call)| call.unit(scope));
        assert!(restored.eq(members.iter().cloned()));
    }
    assert!(cards.next().is_none());
}
