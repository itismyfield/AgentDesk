use super::*;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use crate::services::tui_prompt_dedupe::binding_events as p5;

#[path = "notice_context_tests.rs"]
mod context_tests;

fn launch(c: &Case, resume: bool, native: &str) -> PreparedIncarnation {
    let prepared = if resume {
        PreparedIncarnation::prepare_at(
            "claude",
            &c.logical,
            Some(CHANNEL),
            Some(native),
            true,
            None,
        )
        .unwrap()
    } else {
        PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: OWNER_NONCE.into(),
            tmux_session: c.logical.clone(),
            channel_id: Some(CHANNEL),
            owner_runtime_root: session_host::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: Some(native.into()),
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap()
    };
    std::fs::write(
        session_host::session_temp_path(&c.logical, "spawn_nonce"),
        &prepared.context.execution_nonce,
    )
    .unwrap();
    let proposal = p5::Proposal {
        channel_id: CHANNEL,
        provider: "claude",
        tmux_session: &c.logical,
        session_id: Some(&c.source.session_id),
        path: c.path.to_str().unwrap(),
        replaced: None,
        cause: p5::CauseSource::Launch,
        hook: None,
    };
    assert_eq!(
        p5::record_verified(&proposal, &c.source).unwrap(),
        p5::Committed::Unchanged,
        "a tmux launch/resume of the same source keeps its attachment binding"
    );
    assert_eq!(p5::records_strict(CHANNEL).unwrap().unwrap().len(), 1);
    prepared
}

fn register_current(c: &Case, frame: &str) -> Value {
    use crate::services::tui_prompt_dedupe::binding_context::{self, SpawnNonceMarker};
    let SpawnNonceMarker::Known(nonce) = binding_context::observe_spawn_nonce_marker(&c.logical)
    else {
        panic!("missing launch nonce");
    };
    let context = binding_context::execution_context("claude", &nonce).unwrap();
    assert_eq!(context.tmux_session, c.logical);
    let mut key = registration(&c.path, &c.logical, &nonce, 8821, false);
    key["attempt"]["nonce"] = "notice-attempt".into();
    key["attempt"]["target"]["root"] = context.owner_runtime_root.into();
    key["attempt"]["source"]["offset"] = std::fs::metadata(&c.path).unwrap().len().into();
    history::v2::Registry::runtime()
        .unwrap()
        .prepare(NAMESPACE, &registered_input(&key, frame))
        .unwrap();
    key
}

fn enqueue_collector(c: &Case, key: &Value, frame: &str) {
    let mut bytes = serde_json::to_vec(&json!({"type":"queue-operation","operation":"enqueue",
        "uuid":"resume-enqueue-only","content":frame}))
    .unwrap();
    bytes.push(b'\n');
    append(&c.path, &bytes);
    let (path, key, frame) = (c.path.clone(), key.clone(), frame.to_owned());
    let reader = std::thread::spawn(move || {
        let registry = history::v2::Registry::runtime().unwrap();
        history::v2::with_channel_attempt(
            NAMESPACE,
            &registry.scope_ticket(NAMESPACE, &key),
            &frame,
            None,
            || {
                crate::services::claude_tui::busy_inject::await_receipt(
                    (&path, 0, "notice-attempt", &frame),
                    std::time::Instant::now() + std::time::Duration::from_secs(2),
                    std::time::Duration::from_millis(2),
                )
            },
        )
        .unwrap()
    });
    assert!(
        reader.join().unwrap().is_ok(),
        "the scoped collector ended at enqueue before the user row"
    );
}

#[tokio::test(start_paused = true)]
async fn notice_owner_same_source_resume_excludes_late_imessage_row_after_reopen() {
    let c = Case::new("same-source-resume");
    let first = launch(&c, false, "native");
    let mut actor = c.open();
    c.run(&mut actor).await;
    assert!(
        actor
            .writer_mut_for_test()
            .store()
            .cursor(&c.source)
            .is_some()
    );
    let resumed = launch(&c, true, "native");
    assert_ne!(
        first.context.execution_nonce,
        resumed.context.execution_nonce
    );
    let frame = c.frame();
    let key = register_current(&c, &frame);
    assert_eq!(
        key["attempt"]["target"]["execution_nonce"],
        resumed.context.execution_nonce
    );
    enqueue_collector(&c, &key, &frame);
    c.input("resume-owned", &frame);
    assert!(
        matches!(
            history::observed_attempt_checked(
                "claude",
                &c.logical,
                std::slice::from_ref(&frame),
                Some("resume-owned")
            )
            .unwrap(),
            history::ObservedAttempt::Pending
        ),
        "no exact UUID receipt bypasses census attribution"
    );
    c.run(&mut actor).await;
    let evidence = actor
        .writer_mut_for_test()
        .store()
        .ledger()
        .input_notices()
        .evidence
        .values()
        .find(|e| e.unit_key.as_ref() == Some(&input_key("resume-owned")))
        .unwrap();
    assert_eq!(
        evidence.origin.as_ref().unwrap().execution_nonce,
        first.context.execution_nonce
    );
    c.excluded(&mut actor, "resume-owned");
    drop(actor);
    let mut actor = c.open();
    c.run(&mut actor).await;
    c.excluded(&mut actor, "resume-owned");
    c.input("resume-direct-twin", &frame);
    c.run(&mut actor).await;
    assert!(
        actor
            .writer_mut_for_test()
            .store()
            .ledger()
            .excluded(&input_key("resume-direct-twin"))
            .is_none()
    );
    assert_eq!(c.notices(), 1);
    assert_eq!(actor.notice_debt_extra_for_test(), 0);
}

/// One binding-history read: duplicate `Resolved`, interleaved `Bound` and many unresolved
/// successors still yield the first valid successor's seq as receipt boundary, in linear work.
#[test]
fn notice_boundary_reads_binding_history_linearly_with_same_receipt_boundary() {
    use crate::services::tui_o::store::ledger::input_notices::NoticeOrigin;
    use crate::services::tui_o::writer::binding::{
        BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
    };
    use std::path::PathBuf;
    let (session, nonce) = ("notice-boundary-linear", OWNER_NONCE);
    let src = |name: &str| crate::services::tui_o::shadow::SourceId {
        session_id: name.into(),
        path: PathBuf::from(format!("/t/{name}.jsonl")),
        dev: 1,
        ino: name.len() as u64,
    };
    let mut events: Vec<BindingEvent> = Vec::new();
    let mut push = |record: BindingRecord| {
        let seq = events.len() as u64 + 1;
        events.push(BindingEvent {
            seq,
            channel_id: CHANNEL,
            provider: crate::services::tui_o::shadow::ShadowProvider::Claude,
            tmux_session: session.into(),
            execution_nonce: nonce.into(),
            record,
            committed_at: chrono::Utc::now(),
        });
        seq
    };
    let bound = |old: Option<&str>, new: BindingTarget| BindingRecord::Bound {
        old: old.map(src),
        new,
        cause: BindingCause::Clear,
        parent_hint: None,
        evidence: BindingEvidence {
            hook_event: "SessionStart".into(),
            received_at: chrono::Utc::now(),
            reclaims: false,
        },
    };
    let pending = |name: &str| BindingTarget::Pending {
        payload_session_id: name.into(),
        payload_transcript_path: PathBuf::from(format!("/t/{name}.jsonl")),
    };
    let resolved = |resolves_seq, name: &str| BindingRecord::Resolved {
        resolves_seq,
        source: src(name),
    };
    let original = push(bound(None, BindingTarget::Source(src("a"))));
    // Duplicate Resolved for one Pending: refused.
    let dup = push(bound(Some("a"), pending("dup")));
    push(resolved(dup, "dup"));
    push(resolved(dup, "dup"));
    // A Bound between a Pending and its Resolved: refused.
    let gap = push(bound(Some("a"), pending("gap")));
    push(bound(Some("z"), BindingTarget::Source(src("zz"))));
    push(resolved(gap, "gap"));
    // Same-source rebind is not a succession.
    push(bound(Some("a"), BindingTarget::Source(src("a"))));
    // Many successors that never resolve.
    for i in 0..300 {
        push(bound(Some("a"), pending(&format!("never-{i}"))));
    }
    let first = push(bound(Some("a"), pending("next")));
    let expected = push(resolved(first, "next"));
    let later = push(bound(Some("a"), pending("later")));
    push(resolved(later, "later"));
    let origin = NoticeOrigin {
        record: crate::services::tui_o::shadow::SourceRange {
            source: src("a"),
            start: 0,
            end: 1,
        },
        logical_session: session.into(),
        binding_seq: original,
        execution_nonce: nonce.into(),
    };
    let (seq, visits) =
        crate::services::tui_o::writer::actor::notice_boundary_for_test(&events, &origin);
    assert_eq!(seq, Some(expected));
    assert!(
        visits <= 3 * events.len(),
        "{visits} binding events visited for a {}-event history",
        events.len()
    );
}
