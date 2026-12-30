use super::*;
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::input_facts::native::Projection;
use crate::services::tui_o::writer::input_facts::native::tests::{Fixture, close, queue, user};
use crate::services::tui_o::writer::pieces::{Derived, PieceWork};
use crate::services::tui_o::writer::test_support::{Harness, unit};
use serde_json::{Value, json};
use sha2::Digest;

const A: u64 = 9001;
const B: u64 = 9002;
const C: u64 = 9003;
type Range = std::ops::Range<u64>;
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

fn append(f: &Fixture, rows: &[Value]) -> std::ops::Range<u64> {
    f.append(&rows[..rows.len() - 1]);
    let start = std::fs::metadata(&f.binding.source.path).unwrap().len();
    f.append(&rows[rows.len() - 1..]);
    start..std::fs::metadata(&f.binding.source.path).unwrap().len()
}

fn registrations(
    f: &Fixture,
    anchors: &[(&str, u64)],
) -> Vec<super::super::input_facts::native::Registration> {
    let mut registrations = f.history.native_evidence_registrations().unwrap();
    for registration in &mut registrations {
        let nonce = registration.ticket.key.nonce().unwrap().to_owned();
        let id = anchors
            .iter()
            .find(|(n, _)| *n == nonce)
            .map(|(_, id)| *id)
            .unwrap();
        let ticket = &mut std::sync::Arc::make_mut(registration).ticket;
        let mut key = ticket.key.to_value();
        key["identity"]["primary"] = json!(id);
        ticket.key = key.into();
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
        std::sync::Arc::make_mut(owner.next().unwrap())
            .receipts
            .push(row);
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
        tool_card_members: Vec::new(),
        unit_key: unit(key),
        index: 0,
        payload: key.into(),
        summary: None,
        notice_origin: None,
        reply: Some(ReplyRef::At(Coord {
            source: f.binding.source.clone(),
            range,
        })),
    })
}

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

fn fixed(item: Derived, reply: Option<ReplyRef>) -> Derived {
    let Derived::Piece(mut work) = item else {
        unreachable!("a piece")
    };
    work.reply = reply;
    Derived::Piece(work)
}

fn tool(f: &Fixture, key: &str, range: std::ops::Range<u64>) -> Derived {
    let mut item = piece(f, key, range);
    if let Derived::Piece(work) = &mut item {
        work.unit_key.kind = crate::services::tui_o::shadow::UnitKind::Tool;
    }
    item
}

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

#[tokio::test]
async fn codex_answers_reply_to_the_opener_and_the_steered_message() {
    let mut f = Fixture::new();
    f.binding.provider = crate::services::tui_o::shadow::ShadowProvider::Codex;
    f.register("a", "opens");
    f.register("b", "steers");
    let row = |role: &str, text: &str| {
        json!({"type":"response_item","payload":{"type":"message","role":role,"content":[{"text":text}],
            "internal_chat_message_metadata_passthrough":{"turn_id":"one"}}})
    };
    f.append(&[
        json!({"type":"session_meta","payload":{"id":"parent"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"one"}}),
        row("user", "<environment_context></environment_context>"),
    ]);
    let first = append(&f, &[row("user", "opens"), row("assistant", "one")]);
    let next = append(&f, &[row("assistant", "two")]);
    let last = append(&f, &[row("user", "steers"), row("assistant", "three")]);
    let harness = Harness::new();
    harness.gate.acquired();
    let (mut writer, anchors) = (harness.writer(), Anchors::default());
    writer.attach_reply_anchors(anchors.clone());
    settle(&f, &anchors, &registrations(&f, &[("a", A), ("b", B)]));
    for (key, range) in [("one", first), ("two", next), ("three", last)] {
        assert_eq!(writer.deliver(&piece(&f, key, range)).await, Step::Done);
    }
    let replies = harness.port.reply_to.lock().unwrap().clone();
    assert_eq!(replies, [Some(A), None, Some(B)]);
    assert_eq!(*harness.port.joined.lock().unwrap(), [B]);
}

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

#[tokio::test]
async fn an_answer_after_a_mid_turn_exit_replies_to_its_own_input() {
    check_answer_after_exit("second", false, &[Some(B)]).await;
}

#[tokio::test]
async fn a_same_text_retry_after_a_mid_turn_exit_replies_to_its_own_input() {
    check_answer_after_exit("first", true, &[None, Some(B)]).await;
}

async fn check_answer_after_exit(second: &str, send_card: bool, expected: &[Option<u64>]) {
    let f = Fixture::new();
    let first = f.register("a", "first");
    let cut = append(&f, &[user("u1", "first"), answer("cut")]);
    let harness = Harness::new();
    harness.gate.acquired();
    let (mut writer, anchors) = (harness.writer(), Anchors::default());
    writer.attach_reply_anchors(anchors.clone());
    let offset = if send_card { cut.end } else { 0 };
    if send_card {
        f.receipt(&first, "u1", "first");
        settle(&f, &anchors, &registrations(&f, &[("a", A)]));
        assert_eq!(writer.deliver(&tool(&f, "card", cut)).await, Step::Done);
    }
    f.register("b", second);
    let own = append(&f, &[user("u2", second), answer("own")]);
    f.append(&[close()]);
    let mut inputs = registrations(&f, &[("a", A), ("b", B)]);
    let next = inputs.iter_mut().map(std::sync::Arc::make_mut);
    for r in next.filter(|r| r.ticket.key.primary() == Some(B)) {
        let mut key = r.ticket.key.to_value();
        key["attempt"]["target"]["execution_nonce"] = json!("birth-2");
        key["attempt"]["source"]["offset"] = json!(offset);
        r.ticket.key = key.into();
        let source = r.ticket.source.as_mut().unwrap();
        source.target["execution_nonce"] = json!("birth-2");
        source.offset = offset;
    }
    settle(&f, &anchors, &inputs);
    assert_eq!(writer.deliver(&piece(&f, "own", own)).await, Step::Done);
    assert_eq!(*harness.port.reply_to.lock().unwrap(), expected);
    assert!(harness.port.joined.lock().unwrap().is_empty());
}

#[tokio::test]
async fn http_turn_first_body_posts_without_a_discord_reply() {
    for (id, expected, safety) in [
        (A, Some(A), false),
        (17_219_935_083_925_223_181, None, false),
        (A, Some(A), true),
    ] {
        let f = Fixture::new();
        f.register("start", "prompt");
        let range = append(&f, &[user("opener", "prompt"), answer("first")]);
        let harness = Harness::new();
        harness.gate.acquired();
        let (mut writer, anchors) = (harness.writer(), Anchors::default());
        writer.attach_reply_anchors(anchors.clone());
        settle(&f, &anchors, &registrations(&f, &[("start", id)]));
        let mut body = piece(
            &f,
            if safety {
                "u1#safety_classifier"
            } else {
                "first"
            },
            range,
        );
        if safety && let Derived::Piece(ref mut work) = body {
            work.summary = Some(crate::services::turn_summary_line::Outcome::Failed);
        }
        assert_eq!(writer.deliver(&body).await, Step::Done);
        assert_eq!(*harness.port.reply_to.lock().unwrap(), [expected], "{id}");
    }
}

const NOTICE: &str =
    "<task-notification>\n<task-id>bg</task-id>\n<status>completed</status>\n</task-notification>";

fn notice() -> Value {
    json!({"type":"user", "uuid":"opener", "sessionId":"parent", "turnOrigin":"task_notification",
        "promptSource":"system", "origin":{"kind":"task-notification"}, "message":{"content":NOTICE}})
}

#[test]
fn direct_human_join_splits_ticketless_run() {
    let line = "typed while it ran";
    let mut pasted = user("line", &format!("{NOTICE}\n이 알림의 원인을 분석해 줘"));
    pasted["turnOrigin"] = json!("human");
    pasted["promptSource"] = json!("typed");
    for (case, registered, join, [front, back]) in [
        ("notice, queued", false, command("line", line), [true, true]),
        ("notice, prompt", false, user("line", line), [true, true]),
        ("notice, pasted", false, pasted, [true, true]),
        ("ours, queued", true, command("line", line), [false, false]),
        ("ours, prompt", true, user("line", line), [false, true]),
    ] {
        let f = Fixture::new();
        let (opener, ours) = if registered {
            f.register("b", "ours");
            (user("opener", "ours"), registrations(&f, &[("b", B)]))
        } else {
            (notice(), Vec::new())
        };
        let cut = append(&f, &[opener, answer("front"), join]).start;
        let end = append(&f, &[answer("back"), close()]).end;
        let anchors = Anchors::default();
        settle(&f, &anchors, &ours);
        let expected: Vec<_> = [(front, (0, cut)), (back, (cut, end))]
            .into_iter()
            .filter_map(|(stored, range)| stored.then_some(range))
            .collect();
        assert_eq!(
            anchors
                .ticketless(&f.binding.source)
                .into_iter()
                .map(|s| (s.start, s.end))
                .collect::<Vec<_>>(),
            expected,
            "{case}"
        );
    }
}

#[test]
fn copied_join_receipt_cuts_ticketless_prefix() {
    let f = Fixture::new();
    f.register("b", "ours");
    f.append(&[notice(), answer("front")]);
    f.append(&[queue("enqueue", "ours"), absorbed("ours")]);
    let cut = append(&f, &[command("command", "ours")]).start;
    f.append(&[answer("back"), close()]);
    let mut copied = registrations(&f, &[("b", B)]);
    let registration = std::sync::Arc::make_mut(&mut copied[0]);
    registration.receipts = vec!["command".into()];
    registration.ticket.source.as_mut().unwrap().transcript = "/parent.jsonl".into();
    let anchors = Anchors::default();
    settle(&f, &anchors, &copied);
    assert_eq!(
        anchors
            .ticketless(&f.binding.source)
            .into_iter()
            .map(|s| (s.start, s.end))
            .collect::<Vec<_>>(),
        [(0, cut)]
    );
}

#[test]
fn retried_anchor_survives_an_interrupted_append() {
    use crate::services::tui_o::store::fault::{self, Keep, Step};
    let harness = Harness::new();
    let store = harness.channel();
    let f = Fixture::new();
    let binding = |anchor| AnchorBinding {
        source: f.binding.source.clone(),
        run_start: anchor,
        anchor,
        joined: Vec::new(),
    };
    store.record_anchor(&binding(A)).unwrap();
    let _fault = fault::plant(
        harness._runtime.path(),
        Step::Append(Keep::Half),
        std::io::ErrorKind::StorageFull,
        Some(1),
    );
    let interrupted = store.record_anchor(&binding(B));
    store.record_anchor(&binding(B)).unwrap();
    assert_eq!(store.anchor_bindings().unwrap(), [binding(A), binding(B)]);
    assert!(interrupted.is_err());
}

fn tool_image(mut work: PieceWork) -> Derived {
    use crate::services::tui_o::{shadow::UnitKind, writer::pieces::ImageAttachment};
    let bytes = b"photo".to_vec();
    let sha256 = hex::encode(sha2::Sha256::digest(&bytes));
    work.unit_key.kind = UnitKind::ToolImage;
    work.unit_key.native_key = format!("image:{sha256}");
    Derived::Image(
        work,
        Arc::new(ImageAttachment {
            sha256,
            bytes,
            filename: "photo.png".into(),
        }),
    )
}

#[tokio::test]
async fn body_after_a_tool_image_still_replies_to_its_input() {
    let f = Fixture::new();
    f.register("a", "prompt");
    let photo = append(&f, &[user("u", "prompt"), answer("photo")]);
    let body = append(&f, &[answer("done")]);
    let anchors = Anchors::default();
    settle(&f, &anchors, &registrations(&f, &[("a", A)]));
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    writer.attach_reply_anchors(anchors);
    let Derived::Piece(work) = piece(&f, "photo", photo) else {
        unreachable!()
    };
    assert_eq!(writer.deliver(&tool_image(work)).await, Step::Done);
    assert_eq!(writer.deliver(&piece(&f, "done", body)).await, Step::Done);
    assert_eq!(*harness.port.reply_to.lock().unwrap(), [Some(A), Some(A)]);
}

#[tokio::test]
async fn queued_image_replies_to_its_input_after_source_refresh() {
    use crate::services::tui_o::{
        shadow::ShadowProvider,
        writer::{actor::Actor, binding::BindingLog, pieces::UnitDeriver, rotation::Sources},
    };
    let f = Fixture::new();
    f.register("a", "prompt");
    let range = append(&f, &[user("u", "prompt"), answer("photo")]);
    let anchors = Anchors::default();
    settle(&f, &anchors, &registrations(&f, &[("a", A)]));
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    writer.attach_reply_anchors(anchors);
    let log = Arc::new(BindingLog);
    let mut sources = Sources::new(harness.channel_id, ShadowProvider::Claude, log.clone());
    let mut old = f.binding.source.clone();
    old.ino += 1;
    sources
        .refreshed
        .push((old.clone(), f.binding.source.clone()));
    let mut actor = Actor::new_for_test(
        writer,
        UnitDeriver::new(harness.channel_id, ShadowProvider::Claude),
        sources,
        log,
    );
    let Derived::Piece(mut work) = piece(&f, "photo", range.clone()) else {
        unreachable!()
    };
    work.reply = Some(ReplyRef::At(Coord { source: old, range }));
    let image = tool_image(work);
    actor.owed_mut_for_test().push_back(image);
    actor.persist_notice_evidence_for_test();
    let image = actor.owed_mut_for_test().pop_front().unwrap();
    assert_eq!(
        actor.writer_mut_for_test().deliver(&image).await,
        Step::Done
    );
    assert_eq!(*harness.port.reply_to.lock().unwrap(), [Some(A)]);
}
