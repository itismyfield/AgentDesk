//! A Pending its pane moved past, driven from the hook receiver through the real binding judgment
//! to O: a later Pending, or a later prompt of the bound session, supersedes it and O passes it.

use super::*;
use crate::services::claude_tui::hook_server::adoption_retry::{
    deferred_adoption_count, retry_deferred_claude_adoptions,
};
use crate::services::claude_tui::hook_server::observation_ingress::{
    IngressOutcome, ProceedReason, observe_binding_hook, tests::backdate_fixture_pin,
};
use crate::services::claude_tui::hook_server::relay_receipts::RELAY_PUBLISHED_AT_HEADER;
use crate::services::tui_o::store::rotation::Boundary;
use crate::services::tui_o::writer::binding::BindingLog;
use crate::services::tui_prompt_dedupe::binding_context::{
    BINDING_HEADER, BindingContext, CapturedContext, HookBindingEnvelope, PreparedIncarnation,
};

impl ProducerPane {
    fn history(&self) -> crate::services::claude_tui::source_verify::SourceHistory {
        let marker = crate::services::tmux_common::session_temp_path(self.tmux, "spawn_nonce");
        let nonce = std::fs::read_to_string(marker).unwrap();
        p5::claude_history(CHANNEL, self.tmux, Some(nonce.trim()))
            .unwrap()
            .1
    }
}

/// A channel whose O store starts on launch session `a`'s transcript, and that transcript's path.
fn launched(a: &str) -> (Harness, PathBuf) {
    let mut bound_a = None;
    let harness = Harness::build(|runtime| {
        let path = runtime.join(format!("{a}.jsonl"));
        let body = session_row(a);
        std::fs::write(&path, &body).unwrap();
        let source_id = source_id_for(a, &path).unwrap();
        bound_a = Some(path);
        let delivery_start = body.len() as u64;
        let prefix_hash = hex::encode(Sha256::digest(&body));
        vec![InitSource {
            source_id,
            delivery_start,
            prefix_hash,
        }]
    });
    harness.gate.acquired();
    (harness, bound_a.unwrap())
}

fn kind(event: &BindingEvent) -> String {
    match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(s),
            evidence,
            ..
        } => format!("source:{}:{}", s.session_id, evidence.hook_event),
        BindingRecord::Bound {
            new: BindingTarget::Pending {
                payload_session_id, ..
            },
            ..
        } => format!("pending:{payload_session_id}"),
        BindingRecord::Resolved { source, .. } => format!("resolved:{}", source.session_id),
        BindingRecord::Rejected { .. } => "rejected".into(),
    }
}

/// O applied every logged event without a Pending boundary or a wait, and a restart may adopt it.
fn passed(harness: &Harness, events: &[BindingEvent], tag: &str) {
    let last = events.last().unwrap().seq;
    let checkpoint = harness.channel().binding_checkpoint().unwrap();
    assert_eq!(checkpoint, Some(last), "{tag} checkpoint {events:#?}");
    let rotation = harness.channel().rotation().unwrap();
    let held = |link: &&crate::services::tui_o::store::rotation::SourceLink| {
        matches!(link.boundary, Boundary::Pending { .. })
    };
    assert!(
        !rotation.links.values().any(|l| held(&l)),
        "{tag} no Pending boundary"
    );
    let alarms = harness.alarms.taken();
    let waits = |alarm: &WriterAlarm| {
        matches!(
            alarm,
            WriterAlarm::BindingPending { .. } | WriterAlarm::BoundaryPending { .. }
        )
    };
    assert!(!alarms.iter().any(waits), "{tag} no wait {alarms:?}");
    let logged = crate::services::tui_o::writer::adoption::logged(events);
    assert!(logged.is_ok(), "{tag} adoptable {:?}", logged.err());
}

/// The last record re-pins `s` on its prompt and the pane left `x` for good.
fn reclaimed(pane: &ProducerPane, events: &[BindingEvent], s: &str, x: &str, tag: &str) {
    let last = events.last().map(kind);
    let reclaim = format!("source:{s}:user_prompt_submit");
    assert_eq!(last, Some(reclaim), "{tag} {events:#?}");
    let history = pane.history();
    assert!(history.awaiting.is_none(), "{tag} awaiting {history:?}");
    assert!(history.left.contains_key(x), "{tag} left {history:?}");
}

/// O and the log writer restart on the same log: X's transcript appearing resolves nothing and
/// the bound transcript `out` keeps posting.
async fn restarted(
    harness: &Harness,
    pane: &ProducerPane,
    events: &[BindingEvent],
    x: &str,
    out: &Path,
) {
    let posted = harness.port.posts();
    p5::forget_channel_for_tests(CHANNEL);
    let s = pane.bound().unwrap();
    reclaimed(pane, events, &s, x, "[R5:reclaim_reload]");
    std::fs::write(out.with_file_name(format!("{x}.jsonl")), session_row(x)).unwrap();
    retry_deferred_claude_adoptions();
    append(out, &row("after", "after restart"));
    let bindings = Arc::new(BindingLog);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(6).await;
    let after = bindings.binding_events_since(CHANNEL, 0).unwrap();
    assert_eq!(after, events, "[R5:reclaim_reload] nothing more is logged");
    passed(harness, &after, "[R5:reclaim_reload]");
    let posts = harness.port.posts();
    assert_eq!(
        posts[..],
        [&posted[..], &["after restart".into()]].concat(),
        "[R5:reclaim_reload]"
    );
    halt(stop, task).await;
}

/// Launch A, the pane clears to B, then a /clear X start delivered late logs a Pending; B's next
/// prompt, published after it, supersedes that Pending and O never waits on X.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_current_prompt_after_a_late_clear_reclaims_the_pane() {
    let [a, b, x] = [(); 3].map(|_| uuid::Uuid::new_v4().to_string());
    let (harness, a_path) = launched(&a);
    let path = |session: &str| a_path.with_file_name(format!("{session}.jsonl"));
    let pane = ProducerPane::launch(&a, &a_path);
    let bindings = Arc::new(BindingLog);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    std::fs::write(path(&b), session_row(&b)).unwrap();
    pane.http("SessionStart", Some("clear"), &a, &b, &path(&b), 10);
    pane.http("UserPromptSubmit", None, &a, &b, &path(&b), 11);
    assert_eq!(pane.bound().as_deref(), Some(b.as_str()));
    pane.http("SessionStart", Some("clear"), &a, &x, &path(&x), 40);
    assert_eq!(pane.history().awaiting.map(|w| w.session), Some(x.clone()));
    pane.http("UserPromptSubmit", None, &a, &b, &path(&b), 45);
    append(&path(&b), &row("n1", "b out"));
    let events = bindings.binding_events_since(CHANNEL, 0).unwrap();
    reclaimed(&pane, &events, &b, &x, "[R5:reclaim]");
    polls(6).await;
    passed(&harness, &events, "[R5:reclaim]");
    assert_eq!(harness.port.posts(), ["b out"], "[R5:reclaim] posts");
    halt(stop, task).await;
    restarted(&harness, &pane, &events, &x, &path(&b)).await;
}

#[path = "transition_execution_tests.rs"]
mod transition_execution;
#[path = "transition_host_tests.rs"]
mod transition_host;
