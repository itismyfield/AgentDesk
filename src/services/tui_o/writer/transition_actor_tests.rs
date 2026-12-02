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


#[path = "transition_actor_ba_tests.rs"]
mod ba;
