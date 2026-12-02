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
