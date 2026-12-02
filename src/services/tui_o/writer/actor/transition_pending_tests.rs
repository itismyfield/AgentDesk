use std::pin::pin;
use std::sync::Arc;
use std::time::SystemTime;

use super::transition::Transitions;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::writer::transition_port::{
    Context, Operation, Request, TransitionPort,
};

#[tokio::test]
async fn a_waiting_transition_counts_as_work_before_the_actor_takes_it() {
    let (_stop, stopped) = tokio::sync::watch::channel(false);
    let (port, receiver) = TransitionPort::new(
        1,
        Arc::new(OwnershipGate::default()),
        Arc::new(SystemTime::now),
        stopped.clone(),
    );
    let transitions = Transitions::new(Some(receiver), stopped);
    assert!(!transitions.pending());

    let operation = Operation::Inspect(Request {
        channel: 7,
        cutoff: 1,
        job_id: "inspect".into(),
        operator: "operator".into(),
        at: chrono::Utc::now(),
        reason: "reconcile old source".into(),
        termination: None,
    });
    let context = Context {
        tmux: "pane".into(),
        nonce: "nonce".into(),
        lock: Arc::new(tokio::sync::Mutex::new(())),
        codex: None,
    };
    let mut reply = pin!(port.request(operation, context));
    assert!(futures::poll!(reply.as_mut()).is_pending());
    assert!(transitions.pending());
}
