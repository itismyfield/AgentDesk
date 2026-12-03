//! The O actor's unsettled-rotation projection across clears, and the host's readiness view of it.

use super::*;
use crate::services::tui_o::writer::actor::run_projecting;

fn clear_hop(seq: u64, old: &SourceId, new: &SourceId) -> BindingEvent {
    let target = BindingTarget::Source(new.clone());
    bound(seq, Some(old), target, BindingCause::Clear, Some(old))
}

fn beside(path: &Path, name: &str, session: &str, body: &[u8]) -> (PathBuf, SourceId) {
    let next = path.with_file_name(name);
    std::fs::write(&next, body).unwrap();
    let source = source_id_for(session, &next).unwrap();
    (next, source)
}

fn unsettled(projection: &watch::Receiver<Option<usize>>) -> Option<usize> {
    *projection.borrow()
}

fn herdr_configured() -> crate::config::session_hosts::ForcedSessionHosts {
    crate::config::session_hosts::force_for_test(Some("mac-mini"), &[(CHANNEL, "mac-mini")])
}

// T-C5/T-C7: after a clear the old tail posts before the new source and nothing is posted twice;
// the old source counts as unsettled until O retires it, after its successor was bound.
#[tokio::test(start_paused = true)]
async fn a_cleared_source_stays_unsettled_until_retired_and_its_tail_posts_once() {
    let (harness, a_path, a) = switched_over(&row("m0", "before the clear"));
    let _hosts = herdr_configured();
    let bindings = Arc::new(FakeBindings::new());
    let startup = BindingTarget::Source(a.clone());
    bindings.commit(bound(1, None, startup, BindingCause::Startup, None));
    harness.gate.acquired();
    let (projected, projection) = watch::channel(None);
    let (stop, stopped) = watch::channel(false);
    let resumed = watch::channel(false).0;
    let writer = harness.writer();
    let actor = run_projecting(
        writer,
        ShadowProvider::Claude,
        bindings.clone(),
        stopped,
        resumed,
        projected,
    );
    let task = tokio::spawn(actor);
    append(&a_path, &row("m1", "first"));
    polls(3).await;
    assert_eq!(unsettled(&projection), Some(0));
    append(&a_path, &row("m2", "old tail"));
    let (_, b) = beside(&a_path, "b.jsonl", "s2", &row("n1", "new first"));
    bindings.commit(clear_hop(2, &a, &b));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first", "old tail", "new first"]);
    assert_eq!(unsettled(&projection), Some(1), "bound but not retired");
    polls(12).await;
    assert_eq!(unsettled(&projection), Some(0), "retired once quiet");
    assert_eq!(harness.port.posts(), ["first", "old tail", "new first"]);
    halt(stop, task).await;
}

#[cfg(unix)]
#[path = "rotation_unsettled_resume_tests.rs"]
mod resume;
