//! An Apply runs only on the scope its Inspect approved, compared on admission and each retirement;
//! also the probe deadline's edge and receipts past a busy candidate budget.

use axum::Json;
use serde_json::{Value, json};

use super::route_tests::{self as route, send as routed_send};
use crate::services::claude_tui::source_verify::Visit;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::writer::actor::{force_execution_for_tests, transition_hooks as hooks};
use crate::services::tui_o::writer::binding::BindingCause;
use crate::services::tui_o::writer::host::Readiness;
use crate::services::tui_o::writer::test_support::transition::*;
use crate::services::tui_o::writer::test_support::{CHANNEL, FakeBindings, halt, polls, row};
use crate::services::tui_o::writer::transition_cleanup::scope::ScopeApproval;
use crate::services::tui_o::writer::transition_cleanup::{Request, Termination};
use crate::services::tui_o::writer::transition_port::{
    Context, Hold, Kind, Operation, Outcome, Refused, Reply,
};
use chrono::Utc;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::watch;

// An Apply of the ID an Inspect runs is a conflict, never its promotion: the Inspect ends as one
// and nothing is written.
#[tokio::test(start_paused = true)]
async fn transition_inspect_in_progress_is_never_promoted_by_an_apply_of_its_id() {
    let chain = chain(1);
    let _current = chain.current();
    let actor = run(&chain);
    settle(&chain).await;
    let before = files(&chain.dir());
    let asked = send(
        &actor,
        Operation::Inspect(chain.request(JOB)),
        chain.context(),
    );
    let mut apply = Some((chain.apply(chain.request(JOB)), chain.context()));
    let mut late = None;
    let reply = answered_after(asked, 1, || {
        let (operation, context) = apply.take().unwrap();
        late = Some(send(&actor, operation, context));
    });
    let reply = reply.await.unwrap();
    let conflict = late.unwrap().await.unwrap().unwrap();
    assert_eq!(
        conflict.refused,
        Some(Refused::JobConflict),
        "[T7:inspect_in_progress]"
    );
    assert_eq!(reply.operation, Some(Kind::Inspect), "[T7:not_promoted]");
    assert_eq!(files(&chain.dir()), before, "[T7:writes]");
    halt(actor.stop, actor.task).await;
}
