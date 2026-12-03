//! A channel whose first adoption met an open Legacy turn, driven through the real host: Legacy
//! keeps it while the turn runs, and O adopts it without a restart only once Legacy is done.

use std::sync::atomic::AtomicU64;
use std::time::Duration;

pub(crate) use super::super::host_deferred_support::*;
use super::*;
use crate::services::tui_o::cutover::{BodyClaim, BodySend, claim_then_send};
use crate::services::tui_o::writer::activation::test_hook::Step;

/// Long enough for the host to see a change, wait out its quiet period and retry.
async fn retried() {
    tokio::time::sleep(Duration::from_secs(30)).await;
}

#[tokio::test(start_paused = true)]
async fn an_open_turn_defers_the_adoption_and_its_close_adopts_it_without_a_restart() {
    let open = Open::new();
    let _tasks = open.start().await;
    open.assert_waiting("an open turn defers the adoption");
    let body = Some(BodyClaim::new(CHANNEL, Some(ClaudeTui)));
    let sent = claim_then_send(body, || async { "legacy" }).await;
    assert_eq!(
        sent,
        Ok(BodySend::Sent("legacy")),
        "Legacy sends while it waits"
    );
    retried().await;
    open.assert_waiting("the turn is still open");

    open.close();
    retried().await;
    open.assert_adopted().await;
    assert_eq!(open.facts(), 2);
}

/// A binding log that binds each of `sources` in turn, from seq 1.
fn binds(sources: &[&SourceId]) -> Vec<u8> {
    let event = |(at, source): (usize, &&SourceId)| {
        let target = p5::BindingTarget::Source((*source).clone());
        let mut event: serde_json::Value =
            serde_json::from_slice(&p5_event(CHANNEL, "claude", target)).unwrap();
        event["seq"] = (at as u64 + 1).into();
        [serde_json::to_vec(&event).unwrap(), b"\n".to_vec()].concat()
    };
    sources.iter().enumerate().flat_map(event).collect()
}

#[path = "stall_tests.rs"]
mod stall;
