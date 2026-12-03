//! An operator's transition cleanup sent to a running actor through its run's mailbox, over a
//! real store, real readers and the actor's own loop.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, TimeDelta, Utc};

use super::*;
use crate::services::tui_o::store::CURSOR_DIR;
use crate::services::tui_o::store::fault::{self, Step};
use crate::services::tui_o::store::spool::Cursor;
use crate::services::tui_o::writer::ReaderConfig;
use crate::services::tui_o::writer::actor::{force_execution_for_tests, transition_hooks as hooks};
use crate::services::tui_o::writer::rotation::RETIRED_WATCH;
use crate::services::tui_o::writer::rotation::transition::Watch;
use crate::services::tui_o::writer::test_support::transition::*;
use crate::services::tui_o::writer::transition_cleanup::{
    Owed, Refusal, Request, Termination, Unclear, Verdict,
};
use crate::services::tui_o::writer::transition_port::{
    Context, Hold, Kind, Operation, Outcome, Refused, Reply, ScopeDigest,
};

fn grown(harness: &Harness) -> Vec<WriterAlarm> {
    harness.alarms.taken().into_iter().filter(grew).collect()
}

/// Moves paused time on by `count` polls by hand, as a probe worker still running holds it.
async fn steps(count: u32) {
    for _ in 0..count {
        tokio::time::advance(POLL_INTERVAL).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }
}

/// Clears the hold on the probe workers however the test ends.
struct Release(Arc<AtomicBool>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[tokio::test(start_paused = true)]
async fn codex_observation_real_not_found_retry_is_owed_before_due_and_after_restore() {
    let chain = chain(0);
    let _current = chain.current();
    chain.harness.gate.acquired();
    chain.harness.port.say(BOT + 1, "history readable");
    chain
        .harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(super::Reply::Unsent);
    let mut writer = chain.harness.writer();
    assert_eq!(
        writer
            .deliver(&piece("retry-observation", "owed retry"))
            .await,
        super::Step::Done
    );
    assert!(writer.has_local_retry());
    assert_eq!(writer.store().ledger().unresolved(), None);
    for reopen in 0..2 {
        let actor = run_writer(&chain, None, Arc::default(), writer, ShadowProvider::Claude);
        polls(2).await;
        tokio::time::sleep(std::time::Duration::from_secs(11)).await;
        let reply = ask(
            &actor,
            Operation::Inspect(chain.request(JOB)),
            chain.context(),
        )
        .await;
        assert_eq!(
            reply.summary.unwrap().obligations.unwrap().owed,
            1,
            "retry survives queue0 and reopen {reopen}"
        );
        assert_eq!(chain.harness.port.posts().len(), 1, "retry not due");
        halt(actor.stop, actor.task).await;
        writer = chain.harness.writer();
    }
}

#[path = "transition_actor_bo_tests.rs"]
pub(crate) mod bo;

#[path = "transition_actor_ba_tests.rs"]
mod ba;
