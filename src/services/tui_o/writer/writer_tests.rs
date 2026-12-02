#![cfg(unix)]

use super::binding::{BindingCause, BindingTarget};
use super::deliver::Step;
use super::pieces::Derived;
use super::test_support::{FakeBindings, Harness, bound, piece, switched_over_on};
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::fault::{self, Keep, Step as At};
use crate::services::tui_o::store::ledger::PieceOutcome;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[path = "actor_tests.rs"]
pub(crate) mod actor;

fn owned_source(channel: u64, body: &[u8]) -> (Harness, PathBuf, SourceId, Arc<FakeBindings>) {
    let (harness, path, source) = switched_over_on(channel, body);
    let bindings = Arc::new(FakeBindings::new());
    let target = BindingTarget::Source(source.clone());
    let mut startup = bound(1, None, target, BindingCause::Startup, None);
    startup.channel_id = channel;
    bindings.commit(startup);
    harness.gate.acquired();
    (harness, path, source, bindings)
}

#[tokio::test(start_paused = true)]
async fn a_posted_piece_with_a_failed_receipt_append_is_settled_once_before_the_next_post() {
    let channel = 960_125_801;
    let harness = Harness::build_channel(channel, |_| Vec::new());
    harness.gate.acquired();
    let ledger = harness.port.ledger.lock().unwrap().clone().unwrap();
    let body = |key, payload| {
        let Derived::Piece(mut work) = piece(key, payload) else {
            unreachable!("fixture makes a body piece");
        };
        work.unit_key.channel_id = channel;
        Derived::Piece(work)
    };
    let fault = Arc::new(Mutex::new(None));
    let planted = Arc::clone(&fault);
    *harness.port.on_post.lock().unwrap() = Some(Box::new(move || {
        *planted.lock().unwrap() = Some(fault::plant(
            &ledger,
            At::Append(Keep::Nothing),
            std::io::ErrorKind::StorageFull,
            Some(1),
        ));
    }));
    let mut writer = harness.writer();
    assert_eq!(writer.deliver(&body("m1", "first")).await, Step::Stopped);
    assert!(writer.store().ledger().unresolved().is_some());
    assert_eq!(harness.port.posts(), ["first"]);
    drop(writer);
    *harness.port.on_post.lock().unwrap() = None;
    drop(fault.lock().unwrap().take());

    let mut reopened = harness.writer();
    assert_eq!(reopened.deliver(&body("m2", "second")).await, Step::Done);
    let ledger = reopened.store().ledger();
    assert_eq!(
        ledger.piece(0).unwrap().outcome,
        Some(PieceOutcome::Posted(1000))
    );
    assert_eq!(
        ledger.piece(1).unwrap().outcome,
        Some(PieceOutcome::Posted(1001))
    );
    assert_eq!(harness.port.posts(), ["first", "second"]);
}

#[test]
fn first_post_trace_records_the_first_wire_request_once() {
    use super::boot::{Trace, capture, events};

    capture();
    let trace = Trace::new(7, None, 1, 1);
    trace.first_post(12, 3);
    trace.first_post(13, 3);

    let events = events();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.stage, "first_post");
    assert_eq!((event.details.serial, event.details.epoch), (12, 3));
}

#[tokio::test(start_paused = true)]
async fn a_restarted_writer_recovers_the_newest_post_from_its_ledger() {
    use super::deliver::{forget_posted_for_tests, last_posted};

    let channel = 960_125_809;
    let harness = Harness::build_channel(channel, |_| Vec::new());
    harness.gate.acquired();
    let Derived::Piece(mut body) = piece("m1", "hello") else {
        unreachable!("fixture makes a body piece");
    };
    body.unit_key.channel_id = channel;
    let mut writer = harness.writer();
    assert_eq!(writer.deliver(&Derived::Piece(body)).await, Step::Done);
    assert_eq!(
        writer.store().ledger().piece(0).unwrap().outcome,
        Some(PieceOutcome::Posted(1000))
    );
    drop(writer);

    let _restart = forget_posted_for_tests(channel);
    let _writer = harness.writer();
    assert_eq!(last_posted(channel), Some(1000));
}
