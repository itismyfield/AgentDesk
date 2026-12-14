//! Reachability of the queued-head paste from the automatic entry points alone: inputs arrive
//! through the deliver route, and only the entry points themselves ever call the kickoff.

use std::time::Duration;

use super::*;
use crate::services::discord::busy_followup_retry_store::{RetryClass, input_class};

const CLAUDE: ProviderKind = ProviderKind::Claude;

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let wait = async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .unwrap_or_else(|_| panic!("{what}"));
}

/// Lets work already spawned finish; nothing asserted with it depends on the exact time.
async fn quiet() {
    tokio::time::sleep(Duration::from_millis(400)).await;
}

impl Fixture {
    /// One input through the real route while the session transition is held, so it is queued
    /// rather than typed on arrival; the transition is free again when this returns.
    async fn arrive_held(&self, text: &str) -> MessageId {
        let transition = self
            .shared
            .session_transition_locks
            .lock(self.channel)
            .lock_owned()
            .await;
        self.enqueue(text).await;
        let id = self.queue().await.last().unwrap().message_id;
        drop(transition);
        id
    }

    fn clear_composer_on_enter(&self) {
        let tmux = self.pane.path("tmux");
        let code = std::fs::read_to_string(&tmux).unwrap();
        let enter = format!(r#">> "$d/{}" ;;"#, InjectPane::TRANSCRIPT);
        let submit = format!(
            r#">> "$d/{}"; rm -f "$d/pasted" ;;"#,
            InjectPane::TRANSCRIPT
        );
        assert_eq!(code.matches(&enter).count(), 2);
        std::fs::write(tmux, code.replace(&enter, &submit)).unwrap();
    }

    /// Bodies the pane's transcript acknowledged, in order.
    fn receipts(&self) -> Vec<String> {
        let body = |record: String| {
            let (header, after) = crate::services::tui_input::human_frame::parse(&record)
                .expect("a receipt contains the owned author header");
            assert_eq!((header.name, header.author), (AUTHOR_NAME, "200"));
            after
                .strip_prefix(' ')
                .or_else(|| after.strip_prefix('\n'))
                .expect("one header/body separator")
                .to_string()
        };
        self.pane.records().into_iter().map(body).collect()
    }

    async fn typed(&self, count: usize, what: &str) {
        let wait = async {
            while self.pane.records().len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait)
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "{what}: only {} typed; attempts {:?}",
                    self.pane.records().len(),
                    self.rows()
                )
            });
        assert_eq!(self.pane.records().len(), count, "{what}");
    }

    /// Waits until the channel's automatic attempts have reported `count` rows.
    async fn attempts(&self, count: usize, what: &str) {
        until(what, || self.rows().len() >= count).await;
    }

    fn terminal(&self) -> Vec<u64> {
        let disk = self.disk();
        let Some(terminal) = disk.get("terminal_identities").and_then(Value::as_array) else {
            return Vec::new();
        };
        let primary = |identity: &Value| identity["primary"].as_u64().unwrap();
        terminal.iter().map(primary).collect()
    }

    fn rows(&self) -> Vec<queue_io::queued_head_inject::AttemptRow> {
        self.probe.rows()
    }

    /// The foreground turn still holds the channel and no queued turn was started in its place.
    async fn assert_still_busy(&self) {
        self.assert_holder_kept().await;
        let snapshot = self.shared.mailbox(self.channel).snapshot().await;
        assert!(snapshot.pending_user_dispatch.is_none());
        let transcript = self.pane.path(InjectPane::TRANSCRIPT);
        let state = crate::services::tui_turn_state::observe_claude_jsonl_turn_state(&transcript);
        assert!(state.is_busy(), "the pane stayed busy throughout");
    }
}

/// An enqueue alone reaches a busy pane before any 60-second timer, and inputs queued behind a
/// ready one are typed after it, in order, each once.
#[tokio::test(flavor = "current_thread")]
async fn s3_an_enqueue_alone_types_the_busy_channel_backlog_in_order_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fixture = Fixture::build(6_813_501, "all").await;
    fixture.clear_composer_on_enter();
    let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
    let h = fixture.arrive_held("H waits for the pane").await;
    fixture
        .typed(1, "the enqueue alone must reach the busy pane")
        .await;
    assert_eq!(fixture.receipts(), ["H waits for the pane"]);
    until("H is settled", || fixture.terminal() == [h.get()]).await;
    assert!(fixture.queue().await.is_empty());
    fixture.assert_still_busy().await;

    let transition = fixture
        .shared
        .session_transition_locks
        .lock(fixture.channel)
        .lock_owned()
        .await;
    fixture.enqueue("B next").await;
    // C arrives while B is queued: it waits behind B rather than being typed ahead of it.
    fixture.enqueue("C behind B").await;
    let queue = fixture.queue().await;
    let (b, c) = (queue[0].message_id, queue[1].message_id);
    drop(transition);
    fixture
        .typed(3, "the inputs behind a ready one follow it")
        .await;
    assert_eq!(
        fixture.receipts(),
        ["H waits for the pane", "B next", "C behind B"]
    );
    until("B and C are settled", || {
        fixture.terminal() == [h.get(), b.get(), c.get()]
    })
    .await;
    let typed: Vec<(u64, &str, &str)> = fixture
        .rows()
        .iter()
        .filter(|row| row.outcome == "injected")
        .map(|row| (row.head_message_id, row.outcome, row.head_state))
        .collect();
    assert_eq!(
        typed,
        [
            (h.get(), "injected", "terminal"),
            (b.get(), "injected", "terminal"),
            (c.get(), "injected", "terminal"),
        ]
    );
    fixture.assert_still_busy().await;
}

#[tokio::test(flavor = "current_thread")]
async fn s3_transition_release_types_h_then_b_without_another_input_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fixture = Fixture::build(6_813_502, "all").await;
    fixture.clear_composer_on_enter();
    let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
    let transition = fixture
        .shared
        .session_transition_locks
        .lock(fixture.channel)
        .lock_owned()
        .await;
    fixture.enqueue("H vetoed first").await;
    fixture.enqueue("B behind vetoed H").await;
    fixture
        .attempts(
            1,
            "the queued head was vetoed while the transition was held",
        )
        .await;
    assert_eq!(fixture.rows()[0].reason, "transition_busy");
    assert_eq!(
        fixture.pane.tmux_calls(),
        0,
        "the veto came before the pane"
    );
    let queue = fixture.queue().await;
    let (h, b) = (queue[0].message_id, queue[1].message_id);
    drop(transition);

    fixture
        .typed(2, "the transition release types H and its tail")
        .await;
    assert_eq!(fixture.receipts(), ["H vetoed first", "B behind vetoed H"]);
    until("B is settled", || fixture.terminal() == [h.get(), b.get()]).await;
    assert!(fixture.queue().await.is_empty());
    fixture.assert_still_busy().await;
}

/// A parked input alone is never typed and stays on disk. Ready inputs that arrive behind it are
/// typed in order, each once, and the parked one is still queued afterwards.
#[tokio::test(flavor = "current_thread")]
async fn s3_a_parked_input_is_kept_and_passed_by_the_ready_inputs_behind_it_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fixture = Fixture::build(6_813_505, "all").await;
    fixture.clear_composer_on_enter();
    let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
    let transition = fixture
        .shared
        .session_transition_locks
        .lock(fixture.channel)
        .lock_owned()
        .await;
    fixture.enqueue("P spent its retries").await;
    let p = fixture.queue().await[0].message_id;
    fixture.park(&[p]);
    assert_eq!(
        input_class(&CLAUDE, fixture.channel, &fixture.queue().await[0]),
        RetryClass::Parked
    );
    // Admission may offer a Ready input before its HTTP echo finishes; parking starts this window.
    let offers_at_park = fixture.probe.offers().iter().filter(|id| **id == p).count();
    drop(transition);
    let parked = payloads(items(fixture.disk()));
    let kickoff =
        queue_io::cancel_backstop_test_support::KickoffCompletion::install(fixture.channel);
    queue_io::schedule_post_enqueue_idle_queue_kick(
        fixture.shared.clone(),
        CLAUDE,
        fixture.channel,
    );
    kickoff
        .post_enqueue_snapshots(1, 1, Duration::from_secs(20))
        .await;
    assert_eq!(
        fixture.pane.tmux_calls(),
        0,
        "a parked input is never typed"
    );
    assert_eq!(payloads(items(fixture.disk())), parked);

    let transition = fixture
        .shared
        .session_transition_locks
        .lock(fixture.channel)
        .lock_owned()
        .await;
    fixture.enqueue("H behind parked P").await;
    fixture.enqueue("B behind H").await;
    let queue = fixture.queue().await;
    let (h, b) = (queue[1].message_id, queue[2].message_id);
    drop(transition);
    fixture
        .typed(2, "ready inputs behind a parked one are reached in order")
        .await;
    assert_eq!(fixture.receipts(), ["H behind parked P", "B behind H"]);
    until("H and B are settled", || {
        fixture.terminal() == [h.get(), b.get()]
    })
    .await;
    let left = fixture.queue().await;
    assert_eq!(left.len(), 1);
    assert_eq!(
        (left[0].message_id, left[0].text.as_str()),
        (p, "P spent its retries")
    );
    assert_eq!(
        fixture.probe.offers().iter().filter(|id| **id == p).count(),
        offers_at_park,
        "a parked input is not offered again"
    );
    assert_eq!(
        input_class(&CLAUDE, fixture.channel, &left[0]),
        RetryClass::Parked
    );
    fixture.assert_still_busy().await;
}

#[tokio::test(flavor = "current_thread")]
async fn s3_concurrent_kick_during_a_reserved_owner_types_the_input_once_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fixture = Fixture::build(6_813_506, "all").await;
    fixture.clear_composer_on_enter();
    let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
    let transition = fixture
        .shared
        .session_transition_locks
        .lock(fixture.channel)
        .lock_owned()
        .await;
    queue_io::with_post_enqueue_idle_queue_kick_suppressed(async {
        fixture.enqueue("H raced by two workers").await;
        fixture.enqueue("B behind raced H").await;
    })
    .await;
    let queue = fixture.queue().await;
    let (h, b) = (queue[0].message_id, queue[1].message_id);
    drop(transition);
    let (at_reserved, resume) = inject_hook::park_before_reserve(fixture.channel.get());
    queue_io::schedule_post_enqueue_idle_queue_kick(
        fixture.shared.clone(),
        CLAUDE,
        fixture.channel,
    );
    reached(&at_reserved).await;
    assert_eq!(fixture.disk()["head_injection"]["phase"], "reserved");
    let offered = fixture.probe.offers().iter().filter(|id| **id == h).count();
    queue_io::schedule_post_enqueue_idle_queue_kick(
        fixture.shared.clone(),
        CLAUDE,
        fixture.channel,
    );
    until("the concurrent kick evaluated the reserved head", || {
        !fixture.rows().is_empty()
    })
    .await;
    let again = fixture.probe.offers().iter().filter(|id| **id == h).count();
    assert!(
        again > offered,
        "the concurrent kick offered the same input"
    );
    assert_eq!(
        fixture.pane.tmux_calls(),
        0,
        "the second worker reached no pane"
    );
    assert_eq!(fixture.disk()["head_injection"]["phase"], "reserved");
    resume.notify_one();
    fixture
        .typed(2, "the owner types H once and kicks its tail")
        .await;
    assert_eq!(
        fixture.pane.keys(),
        ["paste-buffer", "send-keys", "paste-buffer", "send-keys"]
    );
    until("B is settled", || fixture.terminal() == [h.get(), b.get()]).await;
    assert_eq!(
        fixture.receipts(),
        ["H raced by two workers", "B behind raced H"]
    );
    assert!(fixture.queue().await.is_empty());
    fixture.assert_still_busy().await;
}

#[tokio::test(flavor = "current_thread")]
async fn s3_a_restored_backlog_is_reached_by_the_reconcile_alone_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fixture = Fixture::new(6_813_521, "all").await;
    fixture.clear_composer_on_enter();
    let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
    let queue = fixture.queue().await;
    let (h, b) = (queue[0].message_id, queue[1].message_id);
    queue_io::spawn_turn_completion_idle_queue_listener(fixture.shared.clone(), CLAUDE);
    fixture
        .typed(
            2,
            "the boot reconcile reaches the busy queue and H wakes its tail",
        )
        .await;
    until("B is settled", || fixture.terminal() == [h.get(), b.get()]).await;
    assert_eq!(fixture.receipts(), ["status?", "distinct tail B"]);
    fixture.assert_still_busy().await;
}

/// A row names a delivery or a kept head only where the actor committed it: an unsettled paste is
/// unknown, an idle pane or a head settled before the claim is unavailable, and no row has text.
#[tokio::test(flavor = "current_thread")]
async fn s3_an_attempt_row_never_reports_a_delivery_the_actor_did_not_commit_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    // One fixture at a time: each owns the thread's REST mock and its own database.
    let unknown_rows = {
        let fixture = Fixture::new(6_813_531, "all").await;
        let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
        let h = fixture.queue().await[0].message_id;
        let (after_effect, resume) =
            inject_hook::park_queued(fixture.channel.get(), "after_effect");
        queue_io::schedule_post_enqueue_idle_queue_kick(
            fixture.shared.clone(),
            CLAUDE,
            fixture.channel,
        );
        reached(&after_effect).await;
        assert!(fixture.pane.transcript_recorded_the_paste());
        assert!(fixture.rows().is_empty(), "no row precedes the settlement");
        crate::services::turn_orchestrator::test_support::fail_queue_saves(fixture.channel, 1);
        resume.notify_one();
        until("the attempt was reported", || !fixture.rows().is_empty()).await;
        let rows = fixture.rows();
        assert_eq!(
            (rows[0].head_message_id, rows[0].outcome, rows[0].head_state),
            (h.get(), "unconfirmed", "unknown"),
            "the pane took the paste but the actor never committed it"
        );
        assert_eq!(fixture.disk()["head_injection"]["phase"], "unknown");

        // The unknown head is never typed again and nothing behind it is typed in its place.
        let calls = fixture.pane.tmux_calls();
        queue_io::schedule_post_enqueue_idle_queue_kick(
            fixture.shared.clone(),
            CLAUDE,
            fixture.channel,
        );
        until("the new event evaluated the unknown head", || {
            fixture.rows().len() >= 2
        })
        .await;
        assert_eq!(fixture.pane.tmux_calls(), calls);
        assert_eq!(fixture.receipts(), ["status?"]);
        let blocked = fixture.rows();
        let last = blocked.last().unwrap();
        assert_eq!((last.outcome, last.head_state), ("blocked", "unknown"));
        blocked
    };

    let idle = Fixture::new(6_813_532, "all").await;
    let _idle_gate = router::busy_inject_support::open_gate(idle.channel.get());
    let transcript = std::fs::read_to_string(idle.pane.path(InjectPane::TRANSCRIPT)).unwrap();
    let ended = format!("{transcript}{{\"type\":\"result\"}}\n");
    idle.pane.set(InjectPane::TRANSCRIPT, &ended);
    idle.pane.idle();
    queue_io::schedule_post_enqueue_idle_queue_kick(idle.shared.clone(), CLAUDE, idle.channel);
    until("the idle attempt was reported", || !idle.rows().is_empty()).await;
    let row = &idle.rows()[0];
    assert_eq!(
        (row.outcome, row.reason, row.head_state),
        ("not_sent", "not_busy", "unavailable"),
        "the idle pane vetoed before any claim"
    );
    // The queued-only lane ends at the paste even where an idle start would now be allowed: it
    // never reaches the dequeue an idle kickoff would take next.
    crate::services::discord::health::end_turn(&idle.shared, idle.channel.get()).await;
    let _ready = router::set_hosted_tui_promote_busy_for_tests(false);
    let dequeue =
        queue_dispatch::kickoff::cancel_backstop_test_support::DequeueRace::install(idle.channel);
    let before = idle.bytes();
    let reason = "queued_only_event";
    let lane = queue_io::kick_queued_only_channel_if_context_available(
        &idle.shared,
        &CLAUDE,
        idle.channel,
        reason,
    );
    tokio::select! {
        () = lane => {}
        arrived = dequeue.wait_for_both(Duration::from_secs(20)) => {
            panic!("the queued-only lane reached the idle dequeue: {arrived:?}")
        }
    }
    assert_eq!(
        idle.bytes(),
        before,
        "the queued-only lane dequeued nothing"
    );
    let snapshot = idle.shared.mailbox(idle.channel).snapshot().await;
    assert_eq!(snapshot.intervention_queue.len(), 2);
    assert!(snapshot.pending_user_dispatch.is_none());
    let text = format!("{unknown_rows:?}{:?}", idle.rows());
    assert!(!text.contains("status?") && !text.contains("distinct tail B"));
    drop(idle);
    drop(_idle_gate);

    let raced = Fixture::build(6_813_533, "all").await;
    let _raced_gate = router::busy_inject_support::open_gate(raced.channel.get());
    let transition = raced
        .shared
        .session_transition_locks
        .lock(raced.channel)
        .lock_owned()
        .await;
    queue_io::with_post_enqueue_idle_queue_kick_suppressed(raced.enqueue("H settled elsewhere"))
        .await;
    drop(transition);
    let h = raced.queue().await[0].clone();
    // The attempt chooses H, then waits on the core lock before its claim.
    let core = raced.shared.core.lock().await;
    let attempt = raced.spawn_kick();
    until("the attempt chose H", || {
        raced.probe.offers().contains(&h.message_id)
    })
    .await;
    let mailbox = raced.shared.mailbox(raced.channel);
    let context = || queue_dispatch::persistence_context(&raced.shared, &CLAUDE, raced.channel);
    let gate = router::queued_head_inject_covers;
    let claim = mailbox.claim_queued_head_if_enabled(
        QueueIdentity::of(&h),
        context(),
        raced.channel,
        None,
        gate,
        crate::services::discord::health::InjectOrigin::queued_head_gate_enabled,
    );
    let QueuedHeadClaim::Reserved(ticket) = claim.await else {
        panic!("the other worker reserves H");
    };
    use crate::services::turn_orchestrator::{HeadOutcome, HeadSettle};
    let may = mailbox.settle_queued_head(ticket, HeadOutcome::MayHaveSent, context());
    let HeadSettle::Committed(Some(ticket)) = may.await else {
        panic!("MayHaveSent was not committed");
    };
    let done = mailbox.settle_queued_head(ticket, HeadOutcome::Injected, context());
    assert!(matches!(done.await, HeadSettle::Committed(None)));
    assert_eq!(raced.terminal(), [h.message_id.get()]);
    drop(core);
    attempt.await.unwrap();
    let rows: Vec<_> = raced
        .rows()
        .iter()
        .map(|row| (row.head_message_id, row.outcome, row.head_state))
        .collect();
    assert_eq!(
        rows,
        [(h.message_id.get(), "not_sent", "unavailable")],
        "this attempt never kept the head the other worker settled"
    );
    assert_eq!(raced.pane.tmux_calls(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn s3_an_unreadable_thread_parent_keeps_the_backlog_watched_until_it_reads_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let parent = ChannelId::new(6_813_540);
    let fixture = Fixture::build_in(6_813_541, "all", Some(parent)).await;
    fixture.clear_composer_on_enter();
    let _gate = router::busy_inject_support::open_gate(parent.get());
    assert!(!router::queued_head_inject_covers(fixture.channel, None));

    let refused = fixture.refuse_channel_reads(true);
    let h = fixture.arrive_held("H in a gated thread").await;
    fixture.enqueue("B in a gated thread").await;
    let b = fixture.queue().await[1].message_id;
    until("the enqueue could not read the parent", || {
        fixture.refuse_channel_reads(true) > refused
    })
    .await;
    assert_eq!(fixture.pane.tmux_calls(), 0);
    quiet().await;
    let refused = fixture.refuse_channel_reads(true);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    until("an unreadable parent was retried", || {
        fixture.refuse_channel_reads(true) > refused
    })
    .await;
    assert_eq!(fixture.pane.tmux_calls(), 0);
    quiet().await;
    fixture.refuse_channel_reads(false);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    fixture
        .typed(2, "successful parent read lets H and B proceed")
        .await;
    until("H and B are settled", || {
        fixture.terminal() == [h.get(), b.get()]
    })
    .await;
    assert_eq!(
        fixture.receipts(),
        ["H in a gated thread", "B in a gated thread"]
    );
    let injected = fixture
        .rows()
        .into_iter()
        .filter(|row| row.outcome == "injected");
    let injected: Vec<u64> = injected.map(|row| row.head_message_id).collect();
    assert_eq!(injected, [h.get(), b.get()]);
    fixture.assert_still_busy().await;
}

#[path = "queued_head_mend_tests.rs"]
mod mend;
