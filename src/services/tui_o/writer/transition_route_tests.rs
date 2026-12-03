//! Requests sent to a real actor over a real store: admission, scope, writes and reply freshness.

use std::collections::BTreeMap;

use axum::Json;
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::services::claude_tui::source_verify::Left;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::writer::actor::{force_execution_for_tests, transition_hooks as hooks};
use crate::services::tui_o::writer::host::Readiness;
use crate::services::tui_o::writer::test_support::transition::*;
use crate::services::tui_o::writer::test_support::{CHANNEL, halt, polls, row};
use crate::services::tui_o::writer::transition_cleanup::{Request, Termination};
use crate::services::tui_o::writer::transition_port::{
    Context, Operation, ScopeDigest, TransitionPort,
};
use chrono::Utc;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;
use tokio::sync::watch;

/// The watches readiness reads, the caller's to move.
struct Watches {
    resumed: watch::Sender<bool>,
    stopping: watch::Sender<bool>,
}

impl Watches {
    fn new(resumed: bool, stopping: bool) -> Self {
        let (resumed, stopping) = (watch::channel(resumed).0, watch::channel(stopping).0);
        Self { resumed, stopping }
    }

    fn host(
        &self,
        ready: &Arc<Readiness>,
        gate: &Arc<OwnershipGate>,
        port: &TransitionPort,
    ) -> impl Drop + use<> {
        let watched = (self.resumed.subscribe(), self.stopping.subscribe());
        ready.host_port_for_test(CHANNEL, gate, port.clone(), watched)
    }
}

type Answer = (StatusCode, Json<Value>);

fn refused(status: StatusCode, result: &str, detail: &str) -> Answer {
    (
        status,
        Json(json!({"ok": false, "result": result, "detail": detail})),
    )
}

thread_local! {
    pub(super) static SENDS: Cell<usize> = const { Cell::new(0) };
    static REPLIED: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

fn on_reply(probe: impl FnOnce() + 'static) {
    REPLIED.with(|slot| *slot.borrow_mut() = Some(Box::new(probe)));
}

fn replied() {
    if let Some(probe) = REPLIED.with(|slot| slot.borrow_mut().take()) {
        probe();
    }
}

/// Sends the operation to the channel's running actor and answers with its reply only while the
/// run it went to is still the channel's current one.
pub(super) async fn send(
    readiness: &Readiness,
    channel: u64,
    context: Context,
    operation: Operation,
) -> Answer {
    let done = match operation {
        Operation::Inspect(_) => "inspected",
        Operation::Apply(..) | Operation::AutomaticApply(..) => "applied",
    };
    let Some(port) = readiness.transition(channel) else {
        let detail = "the channel's writer takes no request now";
        return refused(StatusCode::CONFLICT, "actor_unavailable", detail);
    };
    SENDS.with(|count| count.set(count.get() + 1));
    let reply = match port.request(operation, context).await {
        Ok(reply) => reply,
        Err(detail) => return refused(StatusCode::BAD_GATEWAY, "reply_lost", &detail),
    };
    replied();
    let consumed = readiness.with_transition_reply(channel, &port, reply, |reply| {
        let ok = reply.refused.is_none();
        let result = if ok { done } else { "actor_refused" };
        let status = if ok {
            StatusCode::OK
        } else {
            StatusCode::CONFLICT
        };
        (status, json!({"ok": ok, "result": result, "reply": reply}))
    });
    // Sent already, so a run no longer current or ready is a stale reply, never an unsent one.
    match consumed {
        Ok((status, answer)) => (status, Json(answer)),
        Err(_) => refused(
            StatusCode::CONFLICT,
            "stale_actor_reply",
            "the run that replied is no longer current and ready",
        ),
    }
}

type Routed = tokio::task::JoinHandle<(StatusCode, Json<Value>)>;

fn route(ready: &Arc<Readiness>, context: Context, request: Request) -> Routed {
    let ready = Arc::clone(ready);
    tokio::spawn(async move { send(&ready, CHANNEL, context, Operation::Inspect(request)).await })
}

/// Runs the actor, letting each probe worker finish, until the route answers.
async fn routed(asked: Routed) -> (StatusCode, Value) {
    for _ in 0..300 {
        if asked.is_finished() {
            break;
        }
        polls(1).await;
        hooks::settle_workers();
    }
    let (status, Json(answer)) = asked.await.unwrap();
    (status, answer)
}

fn verdicts(answer: &Value) -> Vec<String> {
    let hops = answer["reply"]["hops"].as_array().unwrap();
    let verdict = |hop: &Value| match &hop["judged"]["verdict"] {
        Value::Object(map) => map.keys().next().unwrap().clone(),
        other => other.to_string(),
    };
    hops.iter().map(verdict).collect()
}

fn pinned(source: &SourceId) -> Value {
    serde_json::to_value(source).unwrap()
}

// The reply reports the history the judgment read, not the one the pane moved to before the
// reply was consumed.
#[tokio::test(start_paused = true)]
async fn transition_route_inspect_reports_the_history_of_the_judgment_not_a_later_one() {
    let chain = chain(1);
    let current = chain.current();
    let actor = run(&chain);
    settle(&chain).await;
    let (ready, watches) = (Arc::new(Readiness::default()), Watches::new(true, false));
    let _hosted = watches.host(&ready, &chain.harness.gate, &actor.port);
    let moved = Rc::new(RefCell::new(None));
    let (later, old) = (Rc::clone(&moved), chain.sources[0].clone());
    on_reply(move || {
        *later.borrow_mut() = Some(force_execution_for_tests(Ok(execution(&old, Utc::now()))))
    });
    let (status, answer) = routed(route(&ready, chain.context(), chain.request(JOB))).await;
    assert!(moved.borrow().is_some(), "[R3:moved_before_consumed]");
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(verdicts(&answer), ["Eligible"], "[R3:judged]");
    let judged = chain.sources.last().unwrap();
    let sessions = json!([["current", judged.session_id, pinned(judged)]]);
    let history = &answer["reply"]["diagnostics"]["history"]["Ok"]["sessions"];
    assert_eq!(*history, sessions, "[R3:same_snapshot]");
    drop(moved.borrow_mut().take());
    drop(current);
    halt(actor.stop, actor.task).await;
}
