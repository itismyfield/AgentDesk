//! The pane history the binding log folds decides left sessions, returns and stale hooks; each
//! hook carries the relay publish time the receiver reads from its header.

use super::*;
use crate::services::claude_tui::hook_server::observation_ingress::{
    IngressOutcome, observe_binding_hook,
};
use crate::services::claude_tui::hook_server::relay_receipts::RELAY_PUBLISHED_AT_HEADER;
use crate::services::claude_tui::source_verify::SourceHistory;
use crate::services::tui_prompt_dedupe::binding_events::{BindingCause, claude_history};
use crate::services::tui_prompt_dedupe::{
    BEFORE_AUTHORITY, claude_session_rotation_for_tmux, register_tmux_runtime_binding,
};
use chrono::{DateTime, Utc};

const T0: i64 = 1_800_000_000;
const ADOPTED: AdoptionHttp = AdoptionHttp::Durable(DurableKind::Adopted);
const PENDING: AdoptionHttp = AdoptionHttp::Durable(DurableKind::Pending);
const REGRESSION: AdoptionHttp =
    AdoptionHttp::Skipped(AdoptSkip::SourceRejected(SourceRejection::Regression));
const CONFLICT: AdoptionHttp = AdoptionHttp::Skipped(AdoptSkip::ResumeConflict);
/// What a waiting Pending's own later hook answers once it resolves.
const RESOLVED: AdoptionHttp = AdoptionHttp::Durable(DurableKind::AlreadyRecorded);

fn at(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(T0 + secs, 0).unwrap()
}

fn signal(event: &str, source: Option<&str>, path: &Path, secs: Option<i64>) -> HookSignal {
    let payload = serde_json::json!({ "source": source, "transcript_path": path });
    HookSignal {
        published_at: secs.map(at),
        ..HookSignal::from_payload(event, &payload)
    }
}

fn start(source: &str, path: &Path, secs: i64) -> HookSignal {
    signal("session_start", Some(source), path, Some(secs))
}

fn stop(path: &Path, secs: i64) -> HookSignal {
    signal("stop", None, path, Some(secs))
}

fn prompt(path: &Path, secs: i64) -> HookSignal {
    signal("user_prompt_submit", None, path, Some(secs))
}

/// Moves `path`'s mtime `secs` away from now.
fn shift_mtime(path: &Path, secs: i64) {
    let now = Utc::now().timestamp() + secs;
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(now, 0)).unwrap();
}

fn kind(event: &BindingEvent) -> String {
    match &event.new {
        BindingTarget::Source(s) => format!("source:{}", s.session_id),
        BindingTarget::Pending {
            payload_session_id, ..
        } => format!("pending:{payload_session_id}"),
        BindingTarget::Resolved { source, .. } => format!("resolved:{}", source.session_id),
        BindingTarget::Rejected {
            payload_session_id,
            reason,
            ..
        } => format!("rejected:{payload_session_id}:{reason}"),
    }
}

/// A pane launched on A under a fresh spawn nonce, logging to its channel.
struct Pane<'l> {
    lane: &'l Lane,
    channel: u64,
    tmux: &'static str,
    a: String,
}

impl<'l> Pane<'l> {
    fn new(lane: &'l Lane, channel: u64, tmux: &'static str) -> Self {
        let a = launched(lane, channel, tmux);
        Self {
            lane,
            channel,
            tmux,
            a,
        }
    }

    fn file(&self, session: &str) -> PathBuf {
        self.lane.touch(session)
    }

    fn path(&self, session: &str) -> PathBuf {
        self.lane.path(session)
    }

    fn send(&self, session: &str, hook: HookSignal) -> AdoptionHttp {
        adopt_from_hook(&self.a, session, &hook)
    }

    /// Adopts each session in turn with a prompt published at its time.
    fn chain(&self, steps: &[(&str, i64)]) {
        for (session, secs) in steps {
            let hook = prompt(&self.file(session), *secs);
            assert_eq!(self.send(session, hook), ADOPTED, "chain step {secs}");
            // Delivery drains each rotation before the next hook, as a settled pane does.
            assert!(clear_claude_session_rotation(self.tmux));
        }
    }

    fn bound(&self) -> Option<String> {
        bound_session(self.tmux)
    }

    fn log(&self) -> Vec<BindingEvent> {
        records_strict(self.channel).unwrap().unwrap()
    }

    fn kinds(&self) -> Vec<String> {
        self.log().iter().map(kind).collect()
    }

    fn naming(&self, session: &str) -> Vec<String> {
        let kinds = self.kinds().into_iter();
        kinds.filter(|k| k.contains(session)).collect()
    }

    fn history(&self) -> SourceHistory {
        let nonce = match observe_spawn_nonce_marker(self.tmux) {
            crate::services::tui_prompt_dedupe::binding_context::SpawnNonceMarker::Known(n) => {
                Some(n)
            }
            _ => None,
        };
        claude_history(self.channel, self.tmux, nonce.as_deref())
            .unwrap()
            .1
    }

    fn raw_lines(&self) -> Vec<serde_json::Value> {
        let text = fs::read_to_string(self.lane.log(self.channel)).unwrap();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// Relaunches the pane on `session` as a new execution.
    fn relaunch(&self, session: &str) {
        stamp(self.tmux);
        let path = self.file(session);
        register_launched_tmux_runtime_binding(self.tmux, claude(&path, session));
    }
}

fn published(value: &serde_json::Value) -> Option<String> {
    value["published_at"].as_str().map(str::to_owned)
}

#[test]
fn a_late_hook_of_a_left_session_is_refused_even_with_the_newest_mtime() {
    let lane = Lane::new();
    let (b, c) = (uuid(), uuid());
    let pane = Pane::new(&lane, 7_700, "n2b-h1");
    pane.chain(&[(&b, 10), (&c, 20)]);
    shift_mtime(&pane.path(&b), 3600);
    for _ in 0..2 {
        assert_eq!(
            pane.send(&b, stop(&pane.path(&b), 15)),
            REGRESSION,
            "[H1:refused]"
        );
    }
    let refused = format!("rejected:{b}:regression");
    let after_c = pane
        .kinds()
        .into_iter()
        .skip_while(|k| *k != format!("source:{c}"));
    assert_eq!(
        after_c.collect::<Vec<_>>(),
        [format!("source:{c}"), refused],
        "[H1:refused]"
    );
    assert_eq!(pane.bound(), Some(c), "[H1:refused]");
}

#[test]
fn live_history_equals_the_history_folded_after_a_restart() {
    let lane = Lane::new();
    let (b, c, d, f, g) = (uuid(), uuid(), uuid(), uuid(), uuid());
    let pane = Pane::new(&lane, 7_710, "n2b-h10");
    pane.chain(&[(&b, 10)]);
    assert_eq!(pane.send(&c, start("clear", &pane.path(&c), 20)), PENDING);
    let (tmux, channel) = (pane.tmux, pane.channel);
    assert!(register_rehydrated_tmux_runtime_binding(
        "claude",
        tmux,
        channel,
        claude(&pane.file(&c), &c)
    ));
    assert!(register_rehydrated_tmux_runtime_binding(
        "claude",
        tmux,
        channel,
        claude(&pane.file(&d), &d)
    ));
    assert_eq!(pane.send(&b, stop(&pane.path(&b), 15)), REGRESSION);
    assert_eq!(pane.send(&f, start("clear", &pane.path(&f), 30)), PENDING);
    assert_eq!(pane.send(&g, prompt(&pane.file(&g), 40)), ADOPTED);
    let live = pane.history();
    forget_channel_for_tests(channel);
    assert_eq!(pane.history(), live, "[H10:equal]");
    assert!(
        live.left.contains_key(&f) && live.left.contains_key(&b),
        "[H10:equal] {live:?}"
    );
    assert_eq!(
        pane.send(&b, stop(&pane.path(&b), 15)),
        REGRESSION,
        "[H10:equal]"
    );
}

/// Sends a hook through the receiver's binding judgment with its relay publish time header.
fn ingress(
    pane: &Pane,
    event: &str,
    session: &str,
    payload: serde_json::Value,
    secs: i64,
) -> IngressOutcome {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        RELAY_PUBLISHED_AT_HEADER,
        at(secs).to_rfc3339().parse().unwrap(),
    );
    observe_binding_hook(
        "claude",
        event,
        Some(&pane.a),
        Some(session),
        &payload,
        &headers,
    )
}

/// A hook through the receiver naming `session`'s transcript, the pane's rotation drained first.
fn http(
    pane: &Pane,
    event: &str,
    session: &str,
    source: Option<&str>,
    secs: i64,
) -> IngressOutcome {
    clear_claude_session_rotation(pane.tmux);
    let payload = serde_json::json!({ "source": source, "transcript_path": pane.path(session) });
    ingress(pane, event, session, payload, secs)
}

fn awaiting(pane: &Pane) -> Option<String> {
    pane.history().awaiting.map(|w| w.session)
}

#[test]
fn only_a_prompt_reclaims_and_only_on_a_complete_history() {
    let lane = Lane::new();
    let (b, x) = (uuid(), uuid());
    let pane = Pane::new(&lane, 8_103, "r5-ups-only");
    pane.chain(&[(&b, 10)]);
    http(&pane, "SessionStart", &x, Some("clear"), 40);
    http(&pane, "Stop", &b, None, 45);
    assert_eq!(awaiting(&pane), Some(x.clone()), "[R5:ups_only]");
    assert_eq!(
        pane.kinds().last(),
        Some(&format!("pending:{x}")),
        "[R5:ups_only]"
    );

    let x = uuid();
    let pane = Pane::new(&lane, 8_104, "r5-incomplete");
    http(&pane, "SessionStart", &x, Some("clear"), 40);
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(lane.log(pane.channel))
        .unwrap();
    std::io::Write::write_all(&mut log, b"{torn but terminated\n").unwrap();
    forget_channel_for_tests(pane.channel);
    assert!(!pane.history().complete);
    let lines = || {
        fs::read_to_string(lane.log(pane.channel))
            .unwrap()
            .lines()
            .count()
    };
    let before = lines();
    let a = pane.a.clone();
    http(&pane, "UserPromptSubmit", &a, None, 45);
    assert_eq!(awaiting(&pane), Some(x.clone()), "[R5:incomplete]");
    assert_eq!(lines(), before, "[R5:incomplete] nothing is logged");
}

/// An in-session /resume to a session the pane never held moves the pane at its start, as a pin
/// that reclaims nothing; a later prompt there still supersedes a late /clear Pending.
#[test]
fn an_interactive_resume_to_an_unseen_session_is_adopted_at_its_start() {
    use crate::services::tui_prompt_dedupe::binding_events::binding_events_judged_since;
    let lane = Lane::new();
    let (c, b, old, x) = (uuid(), uuid(), uuid(), uuid());
    let pane = Pane::new(&lane, 8_105, "r5-resume");
    pane.chain(&[(&c, 20)]);
    pane.file(&old);
    http(&pane, "SessionStart", &old, Some("resume"), 15);
    let refused = format!("rejected:{old}:regression");
    assert_eq!(pane.kinds().last(), Some(&refused), "[R5:stale]");
    assert_eq!(pane.bound(), Some(c.clone()), "[R5:stale]");

    pane.file(&b);
    let resumed = http(&pane, "SessionStart", &b, Some("resume"), 30);
    let adopted = matches!(resumed, IngressOutcome::Durable(DurableKind::Adopted));
    assert!(adopted, "[R5:resume] {resumed:?} {:?}", pane.naming(&b));
    assert_eq!(pane.bound(), Some(b.clone()), "[R5:resume]");
    let last = pane.log().pop().unwrap();
    assert_eq!(
        (kind(&last), last.cause),
        (format!("source:{b}"), BindingCause::Resume),
        "[R5:resume]"
    );
    let reclaims = |pane: &Pane| {
        let judged = binding_events_judged_since(pane.channel, 0).unwrap();
        judged.last().map(|(_, reclaims)| *reclaims)
    };
    assert_eq!(reclaims(&pane), Some(false), "[R5:resume_pin]");

    http(&pane, "SessionStart", &x, Some("clear"), 40);
    assert_eq!(awaiting(&pane), Some(x.clone()), "[R5:resume_reclaim]");
    http(&pane, "UserPromptSubmit", &b, None, 45);
    assert_eq!(awaiting(&pane), None, "[R5:resume_reclaim]");
    assert_eq!(pane.bound(), Some(b.clone()), "[R5:resume_reclaim]");
    assert_eq!(reclaims(&pane), Some(true), "[R5:resume_reclaim]");
}
