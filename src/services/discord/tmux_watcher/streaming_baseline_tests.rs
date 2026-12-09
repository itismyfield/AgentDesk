//! What main does today, losses included, for streaming turns whose row is re-acquired
//! mid-stream and the lifecycle paths a re-acquire binding would reach.

use super::super::super::fixture_test_support::streaming_harness_tests::Observed;
use super::*;

fn isolated(test: &str) -> bool {
    isolated_in("streaming_baseline_tests", test, &[])
}

const T0: &str = "ADK6284 T0 delivered before the watcher attached";
const HEAD: &str = "ADK6284 T1 head streamed before the row existed";
const TAIL: &str = "ADK6284 T1 tail closing the re-acquired turn";
const NEXT: &str = "ADK6284 T2 follow-up turn body";
const DIRECT: &str = "watcher_direct";
const NONCE_MISMATCH: &str = "soft_terminal_no_authority:turn_nonce_mismatch";
const OUTSIDE_FRAME: &str = "soft_terminal_no_authority:turn_start_outside_frame";

fn frame(start: u64, end: u64, route: &str) -> (u64, u64, String) {
    (start, end, route.to_owned())
}

fn turn(prompt: &str, body: &str) -> String {
    format!("{}{}{}", user(prompt), said(body), stop())
}

/// A channel whose transcript holds one turn, durably delivered up to its end `F`.
async fn delivered_t0(case: u64) -> (Harness, u64) {
    let seed = turn("T0", T0);
    let mut h = Harness::new(case, &seed).await;
    let frontier = h.bind_claude_transcript();
    h.commit(0, frontier);
    (h, frontier)
}

/// A watcher attached at `F` with a verified transcript, and T1 streaming until the
/// tick re-acquires a row at `F`.
async fn rowless_turn(case: u64) -> (Harness, u64) {
    let (mut h, f) = delivered_t0(case).await;
    h.spawn(f);
    h.append_claude_progress("T1", HEAD);
    h.until("streaming re-acquire", |h| h.row().is_some()).await;
    (h, f)
}

async fn finish_turn(h: &Harness, body: &str) -> u64 {
    h.append(format!("{}{}", said(body), stop()).as_bytes());
    h.drained("terminal frame").await
}

async fn next_turn(h: &Harness, body: &str) -> u64 {
    h.append(turn("next", body).as_bytes());
    h.drained("next turn frame").await
}

/// A redrive replays the terminal range, which stays uncommitted before O owns the body.
// The verified binding fixture is local to the runtime thread.
#[tokio::test]
async fn rowless_turn_with_a_mid_stream_resume_baseline() {
    if !isolated("rowless_turn_with_a_mid_stream_resume_baseline") {
        return;
    }
    let (h, f) = rowless_turn(1).await;
    h.resume(f);
    let t1 = finish_turn(&h, TAIL).await;
    h.until("resume replay", |h| h.frames().len() == 2).await;
    let t2 = next_turn(&h, NEXT).await;
    let expected = Observed {
        frames: vec![
            frame(f, t1, NONCE_MISMATCH),
            frame(f, t1, DIRECT),
            frame(t1, t2, OUTSIDE_FRAME),
        ],
        copies: vec![vec![1], vec![1], vec![]],
        missing_bytes: NEXT.len(),
        overwritten: 0,
        frontier: Some((0, f)),
        row: Some((f, false)),
    };
    assert_eq!(h.observe(&[HEAD, TAIL, NEXT]), expected);
}
