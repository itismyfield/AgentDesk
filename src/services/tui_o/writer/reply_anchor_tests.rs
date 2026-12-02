use super::*;
use crate::services::tui_o::shadow::capture::renumber;
use crate::services::tui_o::store::{InitSource, fault};
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::input_facts::native::Projection;
use crate::services::tui_o::writer::input_facts::native::tests::{Fixture, close, queue, user};
use crate::services::tui_o::writer::pieces::{Derived, PieceWork};
use crate::services::tui_o::writer::test_support::{Harness, unit};
use serde_json::{Value, json};
use sha2::Digest;

const A: u64 = 9001;
const B: u64 = 9002;

fn absorbed(body: &str) -> Value {
    let mut row = queue("remove", body);
    row["reason"] = json!("absorbed_mid_turn");
    row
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

/// A tool card or turn tail line: the same coordinate under a tool unit.
fn tool(f: &Fixture, key: &str, range: std::ops::Range<u64>) -> Derived {
    let mut item = piece(f, key, range);
    if let Derived::Piece(work) = &mut item {
        work.unit_key.kind = crate::services::tui_o::shadow::UnitKind::Tool;
    }
    item
}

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
