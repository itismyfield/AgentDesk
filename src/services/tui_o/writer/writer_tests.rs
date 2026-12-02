#![cfg(unix)]

use super::binding::{BindingCause, BindingTarget};
use super::confirm::{self, Verdict};
use super::deliver::Step;
use super::pieces::Derived;
use super::test_support::{
    BOT, CHANNEL, FakeBindings, FakePort, Harness, Reply, bound, outcome, piece, switched_over_on,
};
use super::{DiscordPort, PostOutcome, SeenMessage};
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::fault::{self, Keep, Step as At};
use crate::services::tui_o::store::ledger::PieceOutcome;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

#[tokio::test(start_paused = true)]
async fn a_created_reply_by_another_author_is_settled_from_history_rather_than_trusted() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::CreatedByOther);
    assert_eq!(writer.deliver(&piece("m1", "first")).await, Step::Done);
    assert_eq!(outcome(&mut writer, "m1"), Some(PieceOutcome::NotFound));
    assert_eq!(harness.port.posts(), ["first"]);
    assert!(harness.port.history_reads.load(Ordering::SeqCst) > 0);
    let history = harness.port.history.lock().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].author_id, BOT + 1);
    assert_eq!(history[0].content, "first");
}

#[tokio::test(start_paused = true)]
async fn settlement_stays_ambiguous_or_unresolved_when_history_cannot_single_out_the_post() {
    let port = FakePort::default();
    port.say(BOT, "same");
    port.say(BOT, "same");
    let proof = [1001];
    assert_eq!(
        confirm::settle(&port, CHANNEL, 0, "same", false, &proof).await,
        Verdict::Ambiguous(vec![1000, 1001])
    );
    assert_eq!(
        confirm::settle(&port, CHANNEL, 1000, "same", true, &proof).await,
        Verdict::Ambiguous(vec![1001])
    );
    assert_eq!(
        confirm::settle(&port, CHANNEL, 1000, "same", false, &proof).await,
        Verdict::Posted(1001)
    );
    assert_eq!(
        confirm::settle(&port, CHANNEL, 1001, "same", false, &proof).await,
        Verdict::NotFound
    );
    assert!(
        matches!(
            confirm::settle(&port, CHANNEL, 1001, "same", false, &[]).await,
            Verdict::Unresolved(_)
        ),
        "an empty page with no own post read back proves nothing"
    );
    assert!(
        matches!(
            confirm::settle(&port, CHANNEL, 1001, "same", false, &[4242]).await,
            Verdict::Unresolved(_)
        ),
        "an own post gone with a 404 proves nothing"
    );
    port.unreadable.store(true, Ordering::SeqCst);
    assert!(matches!(
        confirm::settle(&port, CHANNEL, 1001, "same", false, &proof).await,
        Verdict::Unresolved(_)
    ));
    port.unreadable.store(false, Ordering::SeqCst);
    port.say(BOT + 1, "someone else");
    assert_eq!(
        confirm::settle(&port, CHANNEL, 1001, "same", false, &[]).await,
        Verdict::NotFound,
        "a listed message shows the history readable"
    );
    let pages = confirm::HISTORY_PAGE * confirm::MAX_PAGES;
    for _ in 0..pages {
        port.say(7, "chatter");
    }
    assert!(matches!(
        confirm::settle(&port, CHANNEL, 0, "same", false, &proof).await,
        Verdict::Unresolved(_)
    ));
    assert_eq!(confirm::judge(&[5], false), Some(Verdict::Posted(5)));
}

struct SlowPages;

impl DiscordPort for SlowPages {
    fn bot_id(&self) -> u64 {
        BOT
    }

    fn post(&self, _: u64, _: String) -> impl Future<Output = PostOutcome> + Send + 'static {
        std::future::pending()
    }

    async fn history_after(&self, _: u64, after: u64) -> Result<Vec<SeenMessage>, String> {
        let just_inside = confirm::READ_TIMEOUT - Duration::from_millis(100);
        tokio::time::sleep(just_inside).await;
        Ok((1..=confirm::HISTORY_PAGE as u64)
            .map(|offset| SeenMessage {
                id: after + offset,
                author_id: BOT + 1,
                content: "chatter".into(),
            })
            .collect())
    }

    async fn message(&self, _: u64, _: u64) -> Result<Option<SeenMessage>, String> {
        Ok(None)
    }
}

#[tokio::test(start_paused = true)]
async fn a_settlement_ends_at_its_deadline_however_slowly_full_pages_arrive() {
    let started = tokio::time::Instant::now();
    let verdict = confirm::settle(&SlowPages, CHANNEL, 0, "same", false, &[]).await;
    let deadline = Duration::from_secs(110);
    assert_eq!(
        verdict,
        Verdict::Unresolved(format!("settlement exceeded {deadline:?}"))
    );
    assert_eq!(started.elapsed(), deadline);
}

#[tokio::test(start_paused = true)]
async fn an_unclear_post_sharing_an_earlier_unsettled_payload_stays_ambiguous() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .extend([Reply::Unsent, Reply::CreatedUnseen]);
    writer.deliver(&piece("m1", "ok")).await;
    writer.deliver(&piece("m2", "ok")).await;
    // No post of this bot yet proves the empty history readable.
    assert!(matches!(
        outcome(&mut writer, "m1"),
        Some(PieceOutcome::Unresolved(_))
    ));
    assert_eq!(
        outcome(&mut writer, "m2"),
        Some(PieceOutcome::Ambiguous(vec![1000]))
    );
    assert_eq!(writer.store().ledger().anchor(), 100);
}

#[path = "tool_card_replay_tests.rs"]
mod tool_card_replay;
#[path = "tool_result_tests.rs"]
mod tool_result_tests;
#[path = "turn_summary_replay_tests.rs"]
mod turn_summary_replay;
