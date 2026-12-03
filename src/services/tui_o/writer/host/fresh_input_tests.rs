use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::writer::actor::codex_submission;
use crate::services::tui_o::writer::suspension::Suspension;
use crate::services::tui_o::writer::transition_port::{self, TransitionPort};

struct Hosted {
    readiness: Arc<Readiness>,
    channel: u64,
    suspension: Suspension,
    submission: codex_submission::Port,
    _submission_receiver: codex_submission::Receiver,
    transition: TransitionPort,
    transition_receiver: transition_port::Receiver,
    _resumed: watch::Sender<bool>,
    _stopping: watch::Sender<bool>,
    _unsettled: watch::Sender<Option<usize>>,
    _owing: Owing,
    _claim: ReadinessClaim,
}

impl Hosted {
    fn new() -> Self {
        let readiness = Arc::new(Readiness::default());
        let channel = 8_700_041;
        let claim = readiness.claim(channel).unwrap();
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        let (resumed, resumed_rx) = watch::channel(true);
        let (stopping, stopping_rx) = watch::channel(false);
        let (unsettled, unsettled_rx) = watch::channel(Some(0));
        let owing = Owing::default();
        let owed = OwedView {
            published: owing.published.subscribe(),
            demand: owing.demand.clone(),
        };
        readiness.track(
            channel,
            Arc::clone(&gate),
            (resumed_rx, unsettled_rx, owed, stopping_rx.clone()),
        );
        let suspension = Suspension::default();
        let (submission, submission_receiver) = codex_submission::Port::new(claim.generation);
        let submission = submission.with_suspension(suspension.clone());
        let (transition, transition_receiver) = TransitionPort::new(
            claim.generation,
            gate,
            Arc::new(std::time::SystemTime::now),
            stopping_rx,
        );
        let transition = transition.with_suspension(suspension.clone());
        {
            let mut live = locked(&readiness.live);
            let live = live.get_mut(&channel).unwrap();
            live.submission = Some(submission.clone());
            live.transition = Some(transition.clone());
        }
        readiness.set(channel, true);
        assert!(readiness.accepts(channel));
        assert!(transition.is_open(), "receiver must remain alive");
        Self {
            readiness,
            channel,
            suspension,
            submission,
            _submission_receiver: submission_receiver,
            transition,
            transition_receiver,
            _resumed: resumed,
            _stopping: stopping,
            _unsettled: unsettled,
            _owing: owing,
            _claim: claim,
        }
    }

    fn suspend(&self) {
        self.suspension.extend(
            "new-test-incarnation".into(),
            [SourceId {
                session_id: "retained-old".into(),
                path: "/unit/unopened-old.jsonl".into(),
                dev: 7,
                ino: 11,
            }],
        );
        assert!(
            self.readiness.accepts(self.channel),
            "ordinary readiness stays true; only strong consumers close"
        );
        assert!(self.transition.is_open());
        assert!(!self.suspension.is_empty());
    }
}

fn reply() -> transition_port::Reply {
    transition_port::Reply::refused("prebuilt-boundary-reply", transition_port::Refused::Busy)
}

fn operation(channel: u64) -> transition_port::Operation {
    transition_port::Operation::Inspect(transition_port::Request {
        channel,
        cutoff: 1,
        job_id: "prebuilt-request".into(),
        operator: "unit".into(),
        at: chrono::Utc::now(),
        reason: "strong boundary test".into(),
        termination: None,
    })
}

fn context() -> transition_port::Context {
    transition_port::Context {
        codex: None,
        tmux: "unit-no-live-target".into(),
        nonce: "unit-no-native-proof".into(),
        lock: Arc::new(tokio::sync::Mutex::new(())),
    }
}

#[test]
fn initial_fresh_refuses_a_closed_actor_even_when_ready_stays_true() {
    static CHANNEL: AtomicU64 = AtomicU64::new(8_701_000);
    let channel = CHANNEL.fetch_add(1, Ordering::SeqCst);
    let readiness = process_readiness();
    let claim = readiness.claim(channel).unwrap();
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let (resumed, resumed_rx) = watch::channel(true);
    let (_stopping, stopping_rx) = watch::channel(false);
    let (_unsettled, unsettled_rx) = watch::channel(Some(0));
    let owing = Owing::default();
    let owed = OwedView {
        published: owing.published.subscribe(),
        demand: owing.demand.clone(),
    };
    readiness.track(channel, gate, (resumed_rx, unsettled_rx, owed, stopping_rx));
    let (submission, _receiver) = codex_submission::Port::new(claim.generation);
    locked(&readiness.live)
        .get_mut(&channel)
        .unwrap()
        .submission = Some(submission);
    readiness.set(channel, true);
    assert!(readiness.accepts(channel));
    assert_eq!(initial_fresh_refusal(channel), None);
    drop(resumed);
    assert!(
        readiness.is_ready(channel),
        "the sticky ready bit must remain set for this negative"
    );
    assert!(
        *locked(&readiness.live)
            .get(&channel)
            .unwrap()
            .resumed
            .borrow()
    );
    assert_eq!(
        initial_fresh_refusal(channel),
        Some("actor_closed"),
        "fresh admission must read the live actor sender rather than trust sticky ready"
    );
}
