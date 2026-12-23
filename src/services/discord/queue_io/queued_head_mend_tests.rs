//! A queued head left Unknown is consumed with no pane input once its transcript proves Claude took
//! it, from the automatic entry points alone; a closed gate, a clear or a failed write leaves it be.

use super::*;
use crate::services::claude_tui::busy_inject::frame;

const SESSION: &str = InjectPane::SESSION;
/// A Claude session other than the one the pane's transcript file is named for.
const OTHER: &str = "7d3e9a10-2c4b-4f6e-8a1d-5b9c0e2f4a6d";
/// Older than every queue clock here, as the fake pane stamps its own records.
const OLD_STAMP: &str = "2026-10-06T00:00:00.000Z";

/// Claude's records of a queued paste it absorbed mid-turn: the enqueue, its removal, and the human
/// prompt command naming the removal's ids.
fn absorbed(prompt: &str, stamp: &str) -> String {
    absorbed_in(prompt, stamp, SESSION)
}

/// As `absorbed`, recorded under `session`.
fn absorbed_in(prompt: &str, stamp: &str, session: &str) -> String {
    let (command, delivery) = ("s2b-command", "s2b-delivery");
    [
        json!({"type": "queue-operation", "operation": "enqueue", "timestamp": stamp,
            "sessionId": session, "content": prompt}),
        json!({"type": "queue-operation", "operation": "remove", "timestamp": stamp,
            "sessionId": session, "content": prompt, "reason": "absorbed_mid_turn",
            "commandUuid": command, "deliveryId": delivery}),
        json!({"type": "attachment", "timestamp": stamp, "sessionId": session,
            "attachment": {"type": "queued_command", "prompt": prompt, "source_uuid": command,
            "delivery_id": delivery, "commandMode": "prompt", "origin": {"kind": "human"},
            "humanTurn": true}}),
    ]
    .map(|record| record.to_string())
    .join("\n")
}

fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl Fixture {
    async fn queued_for_clear(channel: u64, pool: &sqlx::PgPool) -> Self {
        let fixture = Self::build_with_pool(
            channel,
            "all",
            None,
            pool.clone(),
            format!("s2b-head-agent-{channel}"),
        )
        .await;
        Self::seed_queue(fixture).await
    }

    /// H's frame under `nonce`, in the paste block Claude records it in.
    fn wrapped_head(&self, head: MessageId, nonce: &str) -> String {
        let source = format!("discord:{}:{head}", self.channel);
        paste_block(
            "b0ac",
            &frame(&source, "200", AUTHOR_NAME, nonce, "status?"),
            "b0ac",
        )
    }

    fn append(&self, lines: &str) {
        use std::io::Write;
        let path = self.pane.path(InjectPane::TRANSCRIPT);
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        writeln!(file, "{lines}").unwrap();
    }

    /// Leaves H Unknown through a paste that failed after its attempt was recorded.
    async fn unknown_head(&self) -> MessageId {
        let head = self.queue().await[0].message_id;
        self.pane.set("fail_paste", "");
        self.kick().await;
        std::fs::remove_file(self.pane.path("fail_paste")).unwrap();
        assert_eq!(self.disk()["head_injection"]["phase"], "unknown");
        assert!(
            self.pane.keys().is_empty(),
            "the failed paste typed nothing"
        );
        head
    }

    /// The nonce the Unknown head's recorded attempt names.
    fn recorded_nonce(&self) -> String {
        let attempt = &self.disk()["head_injection"]["attempt"];
        let nonce = attempt["nonce"].as_str();
        nonce
            .expect("the attempt is saved before the paste")
            .to_string()
    }

    fn reconciled_rows(&self) -> usize {
        let rows = self.rows();
        let reconciled = rows.iter().filter(|row| row.outcome == "reconciled");
        reconciled
            .filter(|row| row.head_state == "terminal")
            .count()
    }

    /// Binds the pane to `file` in its directory, the binding naming `session` or none.
    fn bind(&self, file: &str, session: Option<&str>) {
        let binding = crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            output_path: self.pane.path(file).display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: session.map(str::to_string),
            last_offset: 0,
            relay_last_offset: None,
        };
        let register = crate::services::tui_prompt_dedupe::register_tmux_runtime_binding;
        register(&self.pane.session(), binding);
    }

    /// A kick that leaves the Unknown head, its queue file and the pane as they were.
    async fn assert_kept(&self, case: &str) {
        let bytes = self.bytes();
        self.kick().await;
        assert_eq!(self.bytes(), bytes, "{case}: the queue file is untouched");
        assert!(self.terminal().is_empty(), "{case}");
        assert_eq!(self.reconciled_rows(), 0, "{case}");
        assert!(self.pane.keys().is_empty(), "{case}: nothing was typed");
    }

    async fn clear_mailbox(&self) {
        let context = crate::services::discord::queue_persistence_context;
        let persistence = context(&self.shared, &CLAUDE, self.channel);
        let _ = self.shared.mailbox(self.channel).clear(persistence).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn s3_a_recorded_paste_left_unknown_is_consumed_after_a_restart_pg() {
    for (channel, moved) in [(6_813_443, false), (6_813_452, true)] {
        recorded_paste_left_unknown(channel, moved).await;
    }
}

async fn recorded_paste_left_unknown(channel: u64, moved: bool) {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let mut fixture = Fixture::new(channel, "all").await;
    let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
    let queue = fixture.queue().await;
    let (h, b) = (queue[0].message_id, queue[1].message_id);
    let budget = Duration::from_secs(20);
    let old = backstop::KickoffCompletion::install(fixture.channel);
    fixture.auto_clear_composer();
    let block = paste_block("b0ac", "@BODY@", "b0ac");
    fixture.pane.set("receipt", &absorbed(&block, OLD_STAMP));
    let (after_effect, resume) = inject_hook::park_queued(fixture.channel.get(), "after_effect");
    queue_io::schedule_post_enqueue_idle_queue_kick(
        fixture.shared.clone(),
        CLAUDE,
        fixture.channel,
    );
    reached(&after_effect).await;
    crate::services::turn_orchestrator::test_support::fail_queue_saves(fixture.channel, 1);
    resume.notify_one();
    old.post_enqueue_snapshots(2, 1, budget).await;
    drop(old);
    assert!(
        fixture
            .rows()
            .iter()
            .any(|row| row.head_message_id == h.get()
                && row.outcome == "unconfirmed"
                && row.head_state == "unknown")
    );
    assert_eq!(fixture.disk()["head_injection"]["phase"], "unknown");
    assert_eq!(fixture.pane.keys(), ["paste-buffer", "send-keys"]);

    if moved {
        let other = serde_json::json!({"identity": {"primary": 1, "queued_generation": 1,
                "sources": [{"message_id": 1, "queued_generation": 1}]},
            "attempt": {"nonce": "0e0e0e0e", "provider": "claude", "source": {"kind": "pre_source"},
                "target": {"owner": "other-pane", "execution_nonce": "spawn"}},
            "original": {"author_id": 7}, "payload": {"frame": "other input"}});
        let history = crate::services::tui_input::human_frame::history::v2::Registry::runtime();
        history.unwrap().prepare("mend-test", &other).unwrap();
    }
    let boot = backstop::KickoffCompletion::install(fixture.channel);
    let (proof_read, commit) = inject_hook::park_queued(channel, "mend_commit");
    fixture.restart(true).await;
    reached(&proof_read).await;
    queue_io::spawn_turn_completion_idle_queue_listener(fixture.shared.clone(), CLAUDE);
    boot.listener_ready(budget).await;
    assert!(
        fixture
            .rows()
            .iter()
            .any(|row| row.head_message_id == h.get()
                && row.outcome == "blocked"
                && row.head_state == "unknown")
    );
    assert!(fixture.terminal().is_empty());
    assert_eq!(fixture.pane.keys(), ["paste-buffer", "send-keys"]);
    commit.notify_one();
    boot.processed(0, budget).await;
    let rows = fixture.rows();
    assert_eq!(
        fixture.terminal(),
        [h.get(), b.get()],
        "B follows: {rows:?}"
    );
    let delivered: Vec<_> = rows
        .iter()
        .filter(|row| row.head_state == "terminal")
        .map(|row| (row.head_message_id, row.outcome))
        .collect();
    assert_eq!(delivered, [(h.get(), "reconciled"), (b.get(), "injected")]);
    assert!(fixture.queue().await.is_empty());
    assert_eq!(
        fixture.pane.keys(),
        ["paste-buffer", "send-keys", "paste-buffer", "send-keys"]
    );
    assert!(
        fixture
            .pane
            .read("buffer")
            .unwrap()
            .ends_with("distinct tail B")
    );
    fixture.assert_still_busy().await;
}

/// A clear during the proof read restores nothing, one after the consume supersedes B untyped, and
/// a file the actor's own clear rewrote back or failed to rewrite holds no head it consumes.
#[tokio::test(flavor = "current_thread")]
async fn s3_a_clear_around_the_proof_neither_revives_nor_types_the_head_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    {
        let fixture = Fixture::queued_for_clear(6_813_447, &pool).await;
        let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
        let h = fixture.unknown_head().await;
        let nonce = fixture.recorded_nonce();
        fixture.append(&absorbed(&fixture.wrapped_head(h, &nonce), &now_stamp()));
        let (at_commit, resume) = inject_hook::park_queued(fixture.channel.get(), "mend_commit");
        let caller = fixture.spawn_kick();
        reached(&at_commit).await;
        fixture.clear_mailbox().await;
        resume.notify_one();
        caller.await.unwrap();
        assert!(fixture.queue().await.is_empty(), "nothing was restored");
        assert!(fixture.terminal().is_empty());
        let disk = fixture.disk();
        assert!(disk.is_array() || disk["head_injection"].is_null());
        assert_eq!(fixture.reconciled_rows(), 0);
        assert!(fixture.pane.keys().is_empty());
    }
    {
        let fixture = Fixture::queued_for_clear(6_813_448, &pool).await;
        let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
        let h = fixture.unknown_head().await;
        let nonce = fixture.recorded_nonce();
        fixture.append(&absorbed(&fixture.wrapped_head(h, &nonce), &now_stamp()));
        fixture.kick().await;
        assert_eq!(fixture.terminal(), [h.get()]);
        fixture.clear_mailbox().await;
        fixture.kick().await;
        assert!(fixture.queue().await.is_empty(), "B was superseded");
        assert_eq!(fixture.terminal(), [h.get()], "H stays submitted");
        assert!(fixture.pane.keys().is_empty(), "neither H nor B was typed");
    }
    {
        let fixture = Fixture::queued_for_clear(6_813_449, &pool).await;
        let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
        let h = fixture.unknown_head().await;
        let nonce = fixture.recorded_nonce();
        fixture.append(&absorbed(&fixture.wrapped_head(h, &nonce), &now_stamp()));
        let stale = fixture.bytes();
        fixture.clear_mailbox().await;
        std::fs::write(fixture.path(), &stale).unwrap();
        fixture.kick().await;
        quiet().await;
        assert_eq!(fixture.bytes(), stale, "nothing was written over it");
        assert!(fixture.queue().await.is_empty());
        assert_eq!(fixture.reconciled_rows(), 0);
        assert!(fixture.pane.keys().is_empty());
    }
    {
        let fixture = Fixture::queued_for_clear(6_813_475, &pool).await;
        let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
        let h = fixture.unknown_head().await;
        let nonce = fixture.recorded_nonce();
        fixture.append(&absorbed(&fixture.wrapped_head(h, &nonce), &now_stamp()));
        let stale = fixture.bytes();
        let fail = crate::services::turn_orchestrator::ChannelMailboxRegistry::fail_clear_removals;
        fail(fixture.channel, false, 2, false);
        fail(fixture.channel, true, 2, false);
        crate::services::turn_orchestrator::test_support::fail_queue_saves(fixture.channel, 2);
        fixture.clear_mailbox().await;
        assert_eq!(fixture.bytes(), stale, "the failed clear left the old file");
        fixture.kick().await;
        quiet().await;
        let context = crate::services::discord::queue_persistence_context;
        let persistence = context(&fixture.shared, &CLAUDE, fixture.channel);
        let mailbox = fixture.shared.mailbox(fixture.channel);
        assert!(mailbox.unknown_queued_head(persistence).await.is_none());
        assert_eq!(fixture.bytes(), stale, "nothing was written over it");
        assert!(fixture.queue().await.is_empty(), "nothing was restored");
        assert_eq!(fixture.reconciled_rows(), 0);
        assert!(fixture.pane.keys().is_empty(), "neither H nor B was typed");
    }
}

/// A second entry point while the first holds the proof reaches neither the pane nor the head, and
/// a failed commit keeps the head Unknown before the same queue; the next kick consumes it once.
#[tokio::test(flavor = "current_thread")]
async fn s3_an_overlapping_kick_or_a_failed_write_never_consumes_twice_or_types_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fixture = Fixture::new(6_813_450, "all").await;
    let _gate = router::busy_inject_support::open_gate(fixture.channel.get());
    let queue = fixture.queue().await;
    let (h, b) = (queue[0].message_id, queue[1].message_id);
    fixture.unknown_head().await;
    let nonce = fixture.recorded_nonce();
    fixture.append(&absorbed(&fixture.wrapped_head(h, &nonce), &now_stamp()));
    let (at_commit, resume) = inject_hook::park_queued(fixture.channel.get(), "mend_commit");
    let first = fixture.spawn_kick();
    reached(&at_commit).await;
    let reason = "idle_queue_backstop";
    queue_io::kick_queued_only_channel_if_context_available(
        &fixture.shared,
        &CLAUDE,
        fixture.channel,
        reason,
    )
    .await;
    assert_eq!(fixture.disk()["head_injection"]["phase"], "unknown");
    crate::services::turn_orchestrator::test_support::fail_queue_saves(fixture.channel, 1);
    resume.notify_one();
    first.await.unwrap();
    assert_eq!(fixture.disk()["head_injection"]["phase"], "unknown");
    assert_eq!(fixture.queue().await.len(), 2);
    assert!(fixture.terminal().is_empty());
    assert!(fixture.pane.keys().is_empty());
    fixture.kick().await;
    until("only the successor is typed after proof commits", || {
        fixture.terminal() == [h.get(), b.get()]
    })
    .await;
    assert_eq!(fixture.reconciled_rows(), 1);
    assert!(fixture.queue().await.is_empty());
    assert_eq!(fixture.pane.keys(), ["paste-buffer", "send-keys"]);
    assert!(
        fixture
            .pane
            .read("buffer")
            .unwrap()
            .ends_with("distinct tail B")
    );
}

/// Proof counts only in the Claude session the bound transcript file is named for: records of
/// another session or a binding naming another session consume nothing; a binding naming it does.
#[tokio::test(flavor = "current_thread")]
async fn s3_a_proof_counts_only_in_the_session_its_bound_file_is_named_for_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (channel, recorded_in, bound) in
        [(6_813_471, OTHER, None), (6_813_474, SESSION, Some(OTHER))]
    {
        let fixture = Fixture::new(channel, "all").await;
        let _gate = router::busy_inject_support::open_gate(channel);
        let h = fixture.unknown_head().await;
        let head = fixture.wrapped_head(h, &fixture.recorded_nonce());
        fixture.append(&absorbed_in(&head, &now_stamp(), recorded_in));
        fixture.bind(InjectPane::TRANSCRIPT, bound);
        let case = format!("records of {recorded_in}, binding {bound:?}");
        fixture.assert_kept(&case).await;
        if bound.is_some() {
            fixture.bind(InjectPane::TRANSCRIPT, Some(SESSION));
            fixture.kick().await;
            assert_eq!(fixture.terminal(), [h.get()]);
            until("the reconciliation attempt is reported", || {
                fixture.reconciled_rows() == 1
            })
            .await;
            assert_eq!(fixture.reconciled_rows(), 1);
            assert!(fixture.pane.keys().is_empty(), "H was not typed");
        }
    }
}

/// A paste that cannot be named in its transcript before it starts, the file unreadable or not
/// named for a session, is handed back untyped, and typed once at the next kick that can name it.
#[tokio::test(flavor = "current_thread")]
async fn s3_an_unnamed_paste_is_handed_back_untyped_and_typed_once_named_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (channel, unnamed) in [(6_813_472, "unreadable"), (6_813_473, "unnamed")] {
        let fixture = Fixture::new(channel, "all").await;
        let _gate = router::busy_inject_support::open_gate(channel);
        let queue = fixture.queue().await;
        let (h, b) = (queue[0].message_id, queue[1].message_id);
        let transcript = fixture.pane.path(InjectPane::TRANSCRIPT);
        if unnamed == "unreadable" {
            let moved = fixture.pane.path("moved");
            let (at_name, resume) = inject_hook::park_queued(channel, "name_paste");
            let caller = fixture.spawn_kick();
            reached(&at_name).await;
            std::fs::rename(&transcript, &moved).unwrap();
            resume.notify_one();
            caller.await.unwrap();
            std::fs::rename(&moved, &transcript).unwrap();
        } else {
            std::fs::copy(&transcript, fixture.pane.path("legacy.jsonl")).unwrap();
            fixture.bind("legacy.jsonl", None);
            fixture.kick().await;
            fixture.bind(InjectPane::TRANSCRIPT, None);
        }
        let rows = fixture.rows();
        let row = rows.last().unwrap();
        assert_eq!(
            (row.outcome, row.reason, row.head_state),
            ("not_sent", "queued_paste_unnamed", "queued"),
            "{unnamed}"
        );
        assert!(fixture.pane.keys().is_empty(), "{unnamed}: nothing typed");
        assert!(fixture.disk()["head_injection"].is_null(), "{unnamed}");
        let ids = |queue: Vec<Intervention>| queue.iter().map(|i| i.message_id).collect::<Vec<_>>();
        assert_eq!(
            ids(fixture.queue().await),
            [h, b],
            "{unnamed}: the queue is kept"
        );

        fixture.kick().await;
        assert_eq!(fixture.terminal(), [h.get()], "{unnamed}");
        assert_eq!(fixture.pane.keys(), ["paste-buffer", "send-keys"]);
    }
}
