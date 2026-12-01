use super::*;
use crate::services::tui_o::shadow::{ShadowProvider, capture::renumber};
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::store::{InitSource, fault};
use crate::services::tui_o::writer::actor::Actor;
use crate::services::tui_o::writer::binding::{BindingCause, BindingRecord, BindingTarget};
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::input_facts::native::Projection;
use crate::services::tui_o::writer::input_facts::native::tests::{Fixture, close, queue, user};
use crate::services::tui_o::writer::pieces::{Derived, PieceWork, UnitDeriver};
use crate::services::tui_o::writer::rotation::Sources;
use crate::services::tui_o::writer::test_support::{
    FakeBindings, Harness, bound, startup_log, unit,
};
use serde_json::{Value, json};
use sha2::Digest;

const A: u64 = 9001;
const B: u64 = 9002;
const C: u64 = 9003;
type Range = std::ops::Range<u64>;
/// A case name, the piece prepared first from the two answers' ranges, and its expected reply.
type Case = (
    &'static str,
    fn(&Fixture, Range, Range) -> Derived,
    Option<u64>,
);

fn absorbed(body: &str) -> Value {
    let mut row = queue("remove", body);
    row["reason"] = json!("absorbed_mid_turn");
    row
}

fn command(id: &str, body: &str) -> Value {
    json!({"type":"attachment","uuid":id,"attachment":{"type":"queued_command","prompt":body,"commandMode":"prompt","origin":{"kind":"human"}}})
}

fn answer(id: &str) -> Value {
    json!({"type":"assistant","uuid":id,"apiBlockIndex":0,"message":{"id":id,"content":[{"type":"text","text":id}]}})
}

/// Appends rows and returns the byte range the last one occupies.
fn append(f: &Fixture, rows: &[Value]) -> std::ops::Range<u64> {
    f.append(&rows[..rows.len() - 1]);
    let start = std::fs::metadata(&f.binding.source.path).unwrap().len();
    f.append(&rows[rows.len() - 1..]);
    start..std::fs::metadata(&f.binding.source.path).unwrap().len()
}

/// The registrations as a restart reads them, each ticket naming its own Discord message.
fn registrations(
    f: &Fixture,
    anchors: &[(&str, u64)],
) -> Vec<super::super::input_facts::native::Registration> {
    let mut registrations = f.history.native_evidence_registrations().unwrap();
    for registration in &mut registrations {
        let nonce = registration.ticket.key["attempt"]["nonce"]
            .as_str()
            .unwrap()
            .to_owned();
        let id = anchors
            .iter()
            .find(|(n, _)| *n == nonce)
            .map(|(_, id)| *id)
            .unwrap();
        registration.ticket.key["identity"]["primary"] = json!(id);
    }
    registrations
}

fn settle(
    f: &Fixture,
    anchors: &Anchors,
    registrations: &[super::super::input_facts::native::Registration],
) {
    let bytes = std::fs::read(&f.binding.source.path).unwrap();
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let (_, projection) = Projection::reopen(f.binding.clone(), bytes.len() as u64, &hash).unwrap();
    let projection = projection.unwrap();
    // As `offer_native`: every receipt is recorded, one per pass, before the runs settle.
    let mut registrations = registrations.to_vec();
    while let Some((namespace, ticket, row)) =
        projection.receipts(&registrations).first().map(|r| {
            let (namespace, ticket) = r.identity();
            (
                namespace.to_owned(),
                ticket.clone(),
                r.record().1.to_owned(),
            )
        })
    {
        let owner = registrations.iter_mut();
        let mut owner = owner.filter(|r| r.namespace == namespace && r.ticket == ticket);
        owner.next().unwrap().receipts.push(row);
    }
    let runs = projection.memberships(&registrations).unwrap();
    anchors.settle(
        &f.binding.source,
        (bytes.len() as u64, String::new()),
        || Ok(runs),
    );
}

fn piece(f: &Fixture, key: &str, range: std::ops::Range<u64>) -> Derived {
    Derived::Piece(PieceWork {
        output_origin: None,
        unit_key: unit(key),
        index: 0,
        payload: key.into(),
        notice_origin: None,
        reply: Some(ReplyRef::At(Coord {
            source: f.binding.source.clone(),
            range,
        })),
    })
}

/// The replies a binary without `Prepared.reply_to` rebuilds: from `ReplyTo` records only.
fn older_replies(harness: &Harness) -> std::collections::BTreeMap<u64, u64> {
    let path = harness.port.ledger.lock().unwrap().clone().unwrap();
    let lines = std::fs::read_to_string(path).unwrap();
    let entries = lines
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["entry"].take());
    let reply =
        |e: Value| (e["type"] == "reply_to").then(|| (e["serial"].as_u64(), e["anchor"].as_u64()));
    entries
        .filter_map(reply)
        .map(|(s, a)| (s.unwrap(), a.unwrap()))
        .collect()
}

/// The piece with its reply source replaced, as a retry or a notice carries it.
fn fixed(item: Derived, reply: Option<ReplyRef>) -> Derived {
    let Derived::Piece(mut work) = item else {
        unreachable!("a piece")
    };
    work.reply = reply;
    Derived::Piece(work)
}

/// A tool card or turn tail line: the same coordinate under a tool unit.
fn tool(f: &Fixture, key: &str, range: std::ops::Range<u64>) -> Derived {
    let mut item = piece(f, key, range);
    if let Derived::Piece(work) = &mut item {
        work.unit_key.kind = crate::services::tui_o::shadow::UnitKind::Tool;
    }
    item
}

/// An input absorbed into a TUI-opened turn, in any absorption order: only its first answer replies
/// to it, never earlier or blank text, a tool card or the tail line; one joined mark.
#[tokio::test]
async fn joined_input_gets_the_merged_answer_in_every_absorption_order() {
    for order in 0..3 {
        let f = Fixture::new();
        f.register("b", "ours");
        let early = append(&f, &[user("external", "direct TUI input"), answer("zero")]);
        f.append(&[queue("enqueue", "ours")]);
        match order {
            0 => f.append(&[absorbed("ours"), command("command", "ours")]),
            1 => f.append(&[command("command", "ours"), absorbed("ours")]),
            _ => f.append(&[absorbed("ours")]),
        }
        let first = append(&f, &[answer("one")]);
        let last = append(&f, &[answer("two"), close()]);
        let harness = Harness::new();
        harness.gate.acquired();
        let (mut writer, anchors) = (harness.writer(), Anchors::default());
        writer.attach_reply_anchors(anchors.clone());
        settle(&f, &anchors, &registrations(&f, &[("b", B)]));
        let Derived::Piece(mut blank) = piece(&f, "blank", first.clone()) else {
            unreachable!("a piece")
        };
        blank.payload = " \n".into();
        for item in [
            piece(&f, "zero", early),
            Derived::Piece(blank),
            tool(&f, "card", first.clone()),
            piece(&f, "first", first),
            piece(&f, "last", last.clone()),
            tool(&f, "tail", last),
        ] {
            assert_eq!(writer.deliver(&item).await, Step::Done, "order={order}");
        }
        assert_eq!(
            *harness.port.reply_to.lock().unwrap(),
            [None, None, None, Some(B), None, None],
            "order={order}"
        );
        assert_eq!(*harness.port.joined.lock().unwrap(), [B], "order={order}");
        let ledger = writer.store().ledger();
        let replies = (0..ledger.next_serial()).filter_map(|s| Some((s, ledger.reply_to(s)?)));
        let current: std::collections::BTreeMap<_, _> = replies.collect();
        assert_eq!(older_replies(&harness), current, "order={order}");
    }
}

/// Joined inputs take answers first in, first out: each gets one reply on the first answer not
/// given to an earlier input, and one left without an answer keeps only its joined mark.
#[tokio::test]
async fn each_joined_input_gets_one_reply() {
    // Whether an answer comes between the two inputs, and how many answers follow the second.
    for (between, after, expected) in [
        (true, 1, &[Some(B), Some(A)][..]),
        (false, 1, &[Some(B)][..]),
        (false, 2, &[Some(B), Some(A)][..]),
    ] {
        let f = Fixture::new();
        f.register("b", "first");
        f.register("c", "second");
        f.append(&[
            user("external", "TUI"),
            queue("enqueue", "first"),
            absorbed("first"),
        ]);
        let one = between.then(|| append(&f, &[answer("one")]));
        let mut answers: Vec<_> = one.into_iter().collect();
        f.append(&[queue("enqueue", "second"), absorbed("second")]);
        answers.extend((0..after).map(|i| append(&f, &[answer(&format!("a{i}"))])));
        f.append(&[close()]);
        let harness = Harness::new();
        harness.gate.acquired();
        let (mut writer, anchors) = (harness.writer(), Anchors::default());
        writer.attach_reply_anchors(anchors.clone());
        settle(&f, &anchors, &registrations(&f, &[("b", B), ("c", A)]));
        for (i, at) in answers.into_iter().enumerate() {
            let item = piece(&f, &format!("p{i}"), at);
            assert_eq!(writer.deliver(&item).await, Step::Done);
        }
        let case = format!("between={between} after={after}");
        assert_eq!(*harness.port.reply_to.lock().unwrap(), expected, "{case}");
        assert_eq!(*harness.port.joined.lock().unwrap(), [B, A], "{case}");
    }
}

/// A `ReplyTo` an older writer left before its `Prepared` belongs to no piece: whichever piece
/// prepares that serial keeps its own reply, also after a restart re-reads the ledger.
#[tokio::test]
async fn reply_to_left_before_its_prepared_is_no_other_pieces_reply() {
    let cases: [Case; 5] = [
        ("same", |f, x, _| piece(f, "x", x), Some(B)),
        ("tool", |f, x, _| tool(f, "card", x), None),
        ("other input", |f, _, y| piece(f, "y", y), Some(C)),
        (
            "retry",
            |f, x, _| fixed(piece(f, "retry", x), Some(ReplyRef::Fixed(A))),
            Some(A),
        ),
        (
            "no reply",
            |f, x, _| fixed(piece(f, "plain", x), None),
            None,
        ),
    ];
    for (case, first, reply) in cases {
        let f = Fixture::new();
        f.register("b", "first");
        f.register("c", "second");
        f.append(&[
            user("u1", "TUI"),
            queue("enqueue", "first"),
            absorbed("first"),
        ]);
        let x = append(&f, &[answer("x")]);
        f.append(&[close(), user("u2", "TUI 2"), queue("enqueue", "second")]);
        f.append(&[absorbed("second")]);
        let y = append(&f, &[answer("y"), close()]);
        let harness = Harness::new();
        harness.gate.acquired();
        let orphan = LedgerEntry::ReplyTo {
            serial: 0,
            anchor: B,
        };
        harness.channel().append_ledger(orphan).unwrap();
        let (mut writer, anchors) = (harness.writer(), Anchors::default());
        writer.attach_reply_anchors(anchors.clone());
        settle(&f, &anchors, &registrations(&f, &[("b", B), ("c", C)]));
        assert_eq!(writer.deliver(&first(&f, x, y)).await, Step::Done, "{case}");
        assert_eq!(*harness.port.reply_to.lock().unwrap(), [reply], "{case}");
        drop(writer);
        let ledger = harness.writer().store().ledger().clone();
        let replies = (ledger.violation(), ledger.reply_to(0));
        assert_eq!(replies, (None, reply), "{case}");
    }
}

/// A row equal to the frame only after trimming, or with an image beside its text, has no exact
/// receipt, so its answer posts without a reference and nothing is marked.
#[tokio::test]
async fn class_hash_match_without_exact_receipt_binds_nothing() {
    let image =
        json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA=="}});
    let mixed = json!({"type":"user","uuid":"u","sessionId":"parent",
        "message":{"content":[{"type":"text","text":"ours"}, image]}});
    for (case, row) in [user("u", " ours "), mixed].into_iter().enumerate() {
        let f = Fixture::new();
        f.register("b", "ours");
        let at = append(&f, &[row, answer("one")]);
        let harness = Harness::new();
        harness.gate.acquired();
        let (mut writer, anchors) = (harness.writer(), Anchors::default());
        writer.attach_reply_anchors(anchors.clone());
        settle(&f, &anchors, &registrations(&f, &[("b", B)]));
        assert_eq!(writer.deliver(&piece(&f, "one", at)).await, Step::Done);
        assert_eq!(
            *harness.port.reply_to.lock().unwrap(),
            [None],
            "case={case}"
        );
        assert!(
            harness.port.joined.lock().unwrap().is_empty(),
            "case={case}"
        );
    }
}

/// A dequeued input is not absorbed: an unrelated prompt opening the next turn binds nothing,
/// while the input's own receipted prompt opens its turn as the reply without a joined mark.
#[tokio::test]
async fn dequeued_input_binds_only_its_own_receipted_prompt() {
    for (case, (prompt, reply)) in [
        (user("foreign", "unrelated input"), None),
        (user("u-b", "ours"), Some(B)),
    ]
    .into_iter()
    .enumerate()
    {
        let f = Fixture::new();
        f.register("b", "ours");
        f.append(&[queue("enqueue", "ours"), queue("dequeue", "")]);
        let at = append(&f, &[prompt, answer("one")]);
        let harness = Harness::new();
        harness.gate.acquired();
        let (mut writer, anchors) = (harness.writer(), Anchors::default());
        writer.attach_reply_anchors(anchors.clone());
        settle(&f, &anchors, &registrations(&f, &[("b", B)]));
        assert_eq!(writer.deliver(&piece(&f, "one", at)).await, Step::Done);
        assert_eq!(
            *harness.port.reply_to.lock().unwrap(),
            [reply],
            "case={case}"
        );
        assert!(
            harness.port.joined.lock().unwrap().is_empty(),
            "case={case}"
        );
    }
}

/// Uniqueness failures and an ordinary withdrawal bind no input, so the answer has no reference.
#[test]
fn ambiguous_or_withdrawn_inputs_bind_nothing() {
    let cases: [(&[&str], &[Value]); 3] = [
        (&["b", "c"], &[queue("enqueue", "ours"), absorbed("ours")]),
        (
            &["b"],
            &[
                queue("enqueue", "ours"),
                queue("enqueue", "ours"),
                absorbed("ours"),
            ],
        ),
        (&["b"], &[queue("enqueue", "ours"), queue("remove", "ours")]),
    ];
    for (case, (nonces, rows)) in cases.iter().enumerate() {
        let f = Fixture::new();
        for nonce in *nonces {
            f.register(nonce, "ours");
        }
        f.append(&[user("external", "direct TUI input")]);
        f.append(rows);
        let at = append(&f, &[answer("one")]);
        let anchors = Anchors::default();
        settle(&f, &anchors, &registrations(&f, &[("b", B), ("c", A)]));
        let coord = Coord {
            source: f.binding.source.clone(),
            range: at,
        };
        assert_eq!(anchors.resolve(&coord), Reply::Unbound, "case={case}");
    }
}

#[tokio::test]
async fn single_opener_only_replies_on_the_first_body_piece() {
    use crate::services::tui_o::shadow::{
        CaptureOutcome, CaptureSource, IDENTITY_VERSION, MAX_READ_BYTES, capture::SourceCapture,
    };
    use crate::services::tui_o::writer::pieces::{SummaryInputs, ToolCardInputs};
    use std::sync::Arc;

    let f = Fixture::new();
    f.register("a", "hello A");
    f.append(&[user("ua", "hello A")]);
    // Fill one tool card and start the next before any body arrives.
    for i in 1..=15 {
        let id = format!("tool-{i}");
        f.append(&[json!({
            "type": "assistant", "uuid": id, "apiBlockIndex": 0,
            "message": {"id": id, "content": [{
                "type": "tool_use", "id": format!("call-{i}"), "name": "Bash",
                "input": {"command": "pwd"}
            }]}
        })]);
    }
    f.append(&[answer("one"), answer("two"), close()]);

    let harness = Harness::build_channel(f.binding.channel_id, |_| Vec::new());
    harness.gate.acquired();
    let (mut writer, anchors) = (harness.writer(), Anchors::default());
    writer.attach_reply_anchors(anchors.clone());
    settle(&f, &anchors, &registrations(&f, &[("a", A)]));

    let source = &f.binding.source;
    let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("transcript capture failed");
    };
    let mut deriver = UnitDeriver::new(harness.channel_id, ShadowProvider::Claude)
        .with_tool_cards(ToolCardInputs {
            known: Default::default(),
            recorded_cards: Default::default(),
            switch: Arc::new(|| true),
        })
        .with_turn_summary(SummaryInputs {
            turn_marks: Default::default(),
            disposed: Default::default(),
            context_window: None,
        });
    deriver.enter_source(source);
    let mut pieces = Vec::new();
    for record in &batch.records {
        let items =
            deriver.derive_scoped(record, source, IDENTITY_VERSION, Err(String::new()), || {
                None
            });
        for item in items {
            if let Derived::Piece(work) = &item {
                pieces.push(work.unit_key.native_key.clone());
            }
            assert_eq!(writer.deliver(&item).await, Step::Done, "{item:?}");
        }
    }
    assert_eq!(
        pieces,
        [
            "tool-14:0#card",
            "tool-15:0#card",
            "one:0",
            "two:0",
            "tool-1:0#turn_end"
        ]
    );
    assert_eq!(
        *harness.port.reply_to.lock().unwrap(),
        [None, None, Some(A), None, None]
    );
    assert!(harness.port.joined.lock().unwrap().is_empty());
}

#[tokio::test]
async fn claude_thinking_reply_eligibility_follows_the_recorded_version() {
    use crate::services::tui_o::shadow::{
        CaptureOutcome, CaptureSource, MAX_READ_BYTES, capture::SourceCapture,
    };

    let subtext = "-# 💭 생각\nsame words";
    let plain = format!("same words\n{}", "x".repeat(2001));
    let fenced = format!("```{}", "x".repeat(1988));
    for (version, has_answer, thinking, has_label) in [
        (9, true, &plain, true),
        (8, true, &plain, false),
        (9, false, &plain, true),
        (9, true, &fenced, false),
    ] {
        let f = Fixture::new();
        f.register("a", "hello A");
        let mut content = vec![json!({"type":"thinking", "thinking":thinking})];
        if has_answer {
            content.extend([
                json!({"type":"text", "text":subtext}),
                json!({"type":"text", "text":"later"}),
            ]);
        }
        f.append(&[
            user("ua", "hello A"),
            json!({"type":"assistant", "uuid":"output", "apiBlockIndex":0,
                "message":{"id":"output", "content":content}}),
            close(),
        ]);
        let harness = Harness::build_channel(f.binding.channel_id, |_| Vec::new());
        harness.gate.acquired();
        let (mut writer, anchors) = (harness.writer(), Anchors::default());
        writer.attach_reply_anchors(anchors.clone());
        settle(&f, &anchors, &registrations(&f, &[("a", A)]));

        let source = &f.binding.source;
        let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
            panic!("transcript capture failed");
        };
        let mut deriver = UnitDeriver::new(harness.channel_id, ShadowProvider::Claude);
        let mut thinking_pieces = 0;
        for record in &batch.records {
            for item in deriver.derive_scoped(record, source, version, Err(String::new()), || None)
            {
                if matches!(&item, Derived::Piece(piece) if piece.unit_key.native_key == "output:0")
                {
                    thinking_pieces += 1;
                }
                assert_eq!(writer.deliver(&item).await, Step::Done, "{item:?}");
            }
        }
        let case = format!("v{version}, has_answer={has_answer}, has_label={has_label}");
        assert!(thinking_pieces > 1, "{case}");
        let mut expected = vec![None; thinking_pieces];
        if version == 8 {
            expected[0] = Some(A);
        }
        let posts = harness.port.posts();
        assert_eq!(posts[0].starts_with("-# 💭 생각\n"), has_label, "{case}");
        if has_answer {
            assert_eq!(&posts[thinking_pieces..], [subtext, "later"], "{case}");
            expected.extend([(version == 9).then_some(A), None]);
        }
        assert_eq!(*harness.port.reply_to.lock().unwrap(), expected, "{case}");
    }
}

/// An untagged idle opener and a tagged input absorbed into its turn: the answer replies to the
/// opener even when it is derived before analysis settles, and only the joined input is marked.
#[tokio::test]
async fn untagged_opener_keeps_the_reply_when_its_answer_arrives_first() {
    let f = Fixture::new();
    f.register("a", "hello A");
    f.register("b", "ours");
    let at = append(
        &f,
        &[
            user("ua", "hello A"),
            queue("enqueue", "ours"),
            absorbed("ours"),
            answer("one"),
        ],
    );
    let harness = Harness::new();
    harness.gate.acquired();
    let (mut writer, anchors) = (harness.writer(), Anchors::default());
    writer.attach_reply_anchors(anchors.clone());
    anchors.track(&f.binding.source);
    assert_eq!(
        writer.deliver(&piece(&f, "answer", at.clone())).await,
        Step::LeaseBusy
    );
    assert!(harness.port.posts().is_empty());
    settle(&f, &anchors, &registrations(&f, &[("a", A), ("b", B)]));
    assert_eq!(writer.deliver(&piece(&f, "answer", at)).await, Step::Done);
    assert_eq!(*harness.port.reply_to.lock().unwrap(), [Some(A)]);
    assert_eq!(*harness.port.joined.lock().unwrap(), [B]);
    assert_eq!(writer.store().ledger().reply_to(0), Some(A));
}

/// Across a source rekey and restart, a tool card's binding from a persisted receipt gives the
/// first answer its anchor though the registrations no longer name it; a later answer posts plain.
#[tokio::test]
async fn restart_recovers_the_same_anchor_before_and_after_its_record() {
    for interrupted in [
        None,
        Some(fault::Step::RefreshBeforeIntent),
        Some(fault::Step::RefreshInstall),
    ] {
        let mut f = Fixture::new();
        f.register("a1", "same");
        f.register("a2", "same");
        f.register("b", "joined");
        let at = append(
            &f,
            &[
                user("u1", "same"),
                queue("enqueue", "joined"),
                absorbed("joined"),
                answer("one"),
            ],
        );
        let mut persisted = registrations(&f, &[("a1", A), ("a2", 9003), ("b", B)]);
        persisted[0].receipts.push("u1".into());
        let harness = saved_source(&f);
        let (mut writer, anchors) = (harness.writer(), Anchors::default());
        writer.attach_reply_anchors(anchors.clone());
        settle(&f, &anchors, &persisted);
        let card = tool(&f, "card", at.clone());
        assert_eq!(writer.deliver(&card).await, Step::Done);
        assert_eq!(*harness.port.reply_to.lock().unwrap(), [None]);
        assert_eq!(*harness.port.joined.lock().unwrap(), [B]);
        let [binding] = writer
            .store()
            .anchor_bindings()
            .unwrap()
            .try_into()
            .unwrap();
        let old = f.binding.source.clone();
        let _device = renumber::shift(&old.path, 1 << 40);
        f.binding.source.dev ^= 1 << 40;
        let new = &f.binding.source;

        let under = harness
            ._runtime
            .path()
            .join(crate::services::tui_o::store::STORE_DIR_NAME)
            .join(harness.channel_id.to_string());
        let planted = interrupted.map(|step| {
            let under = if step == fault::Step::RefreshInstall {
                under.join(crate::services::tui_o::store::CURSOR_DIR)
            } else {
                under.clone()
            };
            fault::plant(&under, step, std::io::ErrorKind::StorageFull, Some(1))
        });
        let refresh = writer.store().refresh_source(&old, new);
        assert_eq!(refresh.is_err(), interrupted.is_some(), "{refresh:?}");
        drop(writer);
        drop(planted);

        let mut restarted = harness.writer();
        if interrupted == Some(fault::Step::RefreshBeforeIntent) {
            assert!(restarted.store().cursor(&old).is_some());
            assert_eq!(
                restarted.store().anchor_bindings().unwrap(),
                [binding.clone()]
            );
            restarted.store().refresh_source(&old, new).unwrap();
        }
        assert!(restarted.store().cursor(new).is_some());
        assert!(restarted.store().cursor(&old).is_none());
        let anchors = Anchors::default();
        restarted.attach_reply_anchors(anchors.clone());
        settle(&f, &anchors, &[]);
        for key in ["recorded", "later"] {
            let item = piece(&f, key, at.clone());
            assert_eq!(restarted.deliver(&item).await, Step::Done);
        }
        assert_eq!(
            *harness.port.reply_to.lock().unwrap(),
            [None, Some(A), None],
            "{interrupted:?}"
        );
        assert_eq!(
            restarted.store().anchor_bindings().unwrap(),
            [AnchorBinding {
                source: new.clone(),
                ..binding
            }]
        );
        assert_eq!(*harness.port.joined.lock().unwrap(), [B]);
    }
}

fn saved_source(f: &Fixture) -> Harness {
    let source = f.binding.source.clone();
    let bytes = std::fs::read(&source.path).unwrap();
    let harness = Harness::build(|_| {
        vec![InitSource {
            source_id: source,
            delivery_start: bytes.len() as u64,
            prefix_hash: hex::encode(sha2::Sha256::digest(&bytes)),
        }]
    });
    harness.gate.acquired();
    harness
}

fn commit_refresh(bindings: &FakeBindings, old: &SourceId, new: &SourceId) {
    let mut event = bound(
        2,
        Some(old),
        BindingTarget::Source(new.clone()),
        BindingCause::SameSessionVerified,
        None,
    );
    let BindingRecord::Bound { evidence, .. } = &mut event.record else {
        unreachable!();
    };
    evidence.hook_event = "stop".into();
    bindings.commit(event);
}

#[tokio::test]
async fn source_rekey_keeps_the_loaded_anchor_without_registrations() {
    let mut f = Fixture::new();
    f.register("a", "hello A");
    let at = append(&f, &[user("ua", "hello A"), answer("one")]);
    let harness = saved_source(&f);
    let mut writer = harness.writer();
    let bindings = startup_log(&mut writer);
    let provider = ShadowProvider::Claude;
    let mut sources =
        Sources::new(harness.channel_id, provider, bindings.clone()).with_native_inputs(true);
    let anchors = sources.reply_anchors().unwrap();
    writer.attach_reply_anchors(anchors.clone());
    sources
        .resume(
            &mut writer,
            &mut UnitDeriver::new(harness.channel_id, provider),
            &mut std::collections::VecDeque::new(),
        )
        .unwrap();
    sources.follow(&mut writer).unwrap();
    settle(&f, &anchors, &registrations(&f, &[("a", A)]));
    let card = tool(&f, "card", at.clone());
    assert_eq!(writer.deliver(&card).await, Step::Done);
    assert_eq!(*harness.port.reply_to.lock().unwrap(), [None]);

    let old = f.binding.source.clone();
    let _device = renumber::shift(&old.path, 1 << 40);
    f.binding.source.dev ^= 1 << 40;
    commit_refresh(&bindings, &old, &f.binding.source);
    sources.follow(&mut writer).unwrap();
    settle(&f, &anchors, &[]);
    assert_eq!(writer.deliver(&piece(&f, "first", at)).await, Step::Done);
    assert_eq!(*harness.port.reply_to.lock().unwrap(), [None, Some(A)]);
}

#[tokio::test]
async fn source_rekey_moves_the_owed_reply_coordinate() {
    let mut f = Fixture::new();
    let at = append(&f, &[user("ua", "hello A"), answer("one")]);
    let harness = saved_source(&f);
    let mut writer = harness.writer();
    let bindings = startup_log(&mut writer);
    let provider = ShadowProvider::Claude;
    let sources =
        Sources::new(harness.channel_id, provider, bindings.clone()).with_native_inputs(true);
    let anchors = sources.reply_anchors().unwrap();
    writer.attach_reply_anchors(anchors.clone());
    let deriver = UnitDeriver::new(harness.channel_id, provider);
    let mut actor = Actor::new_for_test(writer, deriver, sources, bindings.clone());
    actor.refresh_for_test(provider).await.unwrap();
    actor.resume_sources_for_test().unwrap();
    actor.read_sources_for_test();
    assert!(!actor.writer_for_test().is_stopped());
    actor
        .owed_mut_for_test()
        .push_back(piece(&f, "owed", at.clone()));
    let Derived::Piece(mut fixed) = piece(&f, "fixed", at.clone()) else {
        unreachable!();
    };
    fixed.reply = Some(ReplyRef::Fixed(B));
    actor.owed_mut_for_test().push_back(Derived::Piece(fixed));

    let old = f.binding.source.clone();
    let _device = renumber::shift(&old.path, 1 << 40);
    f.binding.source.dev ^= 1 << 40;
    commit_refresh(&bindings, &old, &f.binding.source);
    actor.refresh_for_test(provider).await.unwrap();
    actor.read_sources_for_test();
    assert!(!actor.writer_for_test().is_stopped());
    assert_eq!(
        actor
            .writer_mut_for_test()
            .store()
            .binding_checkpoint()
            .unwrap(),
        Some(2)
    );
    anchors.settle(&f.binding.source, (at.end, String::new()), || {
        Ok(vec![RunAnchor {
            opener: Some(A),
            ..RunAnchor::opened(at.start)
        }])
    });
    let works: Vec<_> = actor.owed_mut_for_test().drain(..).collect();
    assert_eq!(works.len(), 2);
    for work in works {
        assert_eq!(actor.writer_mut_for_test().deliver(&work).await, Step::Done);
    }
    assert_eq!(*harness.port.reply_to.lock().unwrap(), [Some(A), Some(B)]);
}
