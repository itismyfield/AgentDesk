use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::super::tui_task_card::BACKGROUND_COMMAND_LABEL;
use super::*;

fn visible(content: &str) -> std::borrow::Cow<'_, str> {
    crate::domain::outbound::alert_origin::strip_operational_alert_origin(content).0
}

#[test]
fn finished_background_notice_never_becomes_a_turn() {
    const PROVIDER_BOT: u64 = 2002;
    for (status, ending) in [
        ("completed", "completed (exit code 0)"),
        ("failed", "failed with exit code 1"),
        ("killed", "was stopped"),
    ] {
        let event = TaskCardEvent::from_task_prompt(
            4_912,
            "claude",
            "fixture",
            &format!(
                "<task-notification><task-id>t</task-id><status>{status}</status><summary>Background command \"short task\" {ending}</summary></task-notification>"
            ),
        );
        for line in [event.footer_only_marker_content(), event.payload.render(1)] {
            assert!(
                !crate::services::chat::turn_admission::is_allowed_turn_sender(
                    &[PROVIDER_BOT],
                    None,
                    PROVIDER_BOT,
                    true,
                    &line,
                ),
                "{line}"
            );
        }
    }
}

fn store_background_calls(root: &std::path::Path, channel: u64) {
    let row = |id: &str, repl: Option<&str>, own: Option<&str>, parent: Option<&str>| {
        serde_json::json!({
            "key": {"channel_id": channel, "provider": "claude", "native_key": id, "kind": "tool"},
            "status": "✓",
            "meta": {"id": id, "label": "Bash", "summary": own, "repl_summary": repl,
                "claude_poll": false, "described": own.is_some(), "repl_parent": parent}
        })
    };
    let rows = [
        row("repl", Some("저장소 & 점검"), None, None),
        row("inner", None, None, Some("repl")),
        row("own", None, Some("빌드"), Some("repl")),
    ];
    let line = serde_json::json!({"at": "2026-12-27T00:00:00Z",
        "entry": {"type": "tool_card", "entry": {"state": "closed", "rows": rows}}});
    let dir = root.join("o_store").join(channel.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ledger.jsonl"), format!("{line}\n")).unwrap();
}

#[test]
fn footer_only_marker_is_one_bounded_sanitized_status_summary() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    store_background_calls(root.path(), 4912);
    let call = |tool: &str, status: &str, summary: &str| {
        TaskCardEvent::from_task_prompt(
            4912,
            "claude",
            "fixture",
            &format!(
                "<task-notification><task-id>one</task-id><tool-use-id>{tool}</tool-use-id><status>{status}</status><summary>{summary}</summary></task-notification>"
            ),
        )
        .named()
    };
    let event = |status: &str, summary: &str| call("own", status, summary);
    let ok = ("completed", "completed (exit code 0)");
    let failed = ("failed", "failed with exit code 2");
    let mut wrong = Vec::new();
    for (tool, (status, ending), expected) in [
        ("inner", ok, "✅ 완료 · 저장소 & 점검"),
        ("inner", failed, "❌ 실패 · 저장소 & 점검 (종료 코드 2)"),
        ("repl", ok, "✅ 완료 · 저장소 & 점검"),
        ("lost", ok, "✅ 완료 · grep"),
        ("lost", failed, "❌ 실패 · grep (종료 코드 2)"),
        ("lost", ("killed", "was stopped"), "🛑 멈춤 · grep"),
    ] {
        let command = "cd /tmp/x &amp;&amp; grep -c \"a b\" log\nwc -l log";
        let summary = format!("Background command \"{command}\" {ending}");
        let event = call(tool, status, &summary);
        for line in [event.footer_only_marker_content(), event.payload.render(1)] {
            let line = visible(&line).into_owned();
            if line != format!("-# {expected}") {
                wrong.push((tool, line));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    for (status, summary, expected) in [
        (
            "completed",
            r#"Background command "cargo build" completed (exit code 0)"#,
            "-# ✅ 완료 · 빌드",
        ),
        (
            "killed",
            r#"Background command "cargo build" was stopped by Claude"#,
            "-# 🛑 멈춤 · 빌드",
        ),
        (
            "completed",
            "&lt;tool-use-id&gt; private",
            "-# ✅ 작업 완료",
        ),
        (
            "completed",
            "Background command &quot;two\nlines&quot;\n``` done",
            "-# ✅ Background command \"빌드\" ` ` ` done",
        ),
    ] {
        assert_eq!(
            visible(&event(status, summary).footer_only_marker_content()),
            expected
        );
    }
    for (code, expected) in [
        (1, "❌ 실패 · 빌드 (종료 코드 1)"),
        (139, "❌ 실패 · 빌드 (종료 코드 139)"),
        (130, "🛑 멈춤 · 빌드 (종료 코드 130)"),
        (137, "🛑 멈춤 · 빌드 (종료 코드 137)"),
        (143, "🛑 멈춤 · 빌드 (종료 코드 143)"),
        (144, "🛑 멈춤 · 빌드 (종료 코드 144)"),
    ] {
        let summary = format!(r#"Background command "cargo build" failed with exit code {code}"#);
        let event = event("failed", &summary);
        assert_eq!(
            visible(&event.footer_only_marker_content()),
            format!("-# {expected}")
        );
        assert_eq!(visible(&event.payload.render(1)), format!("-# {expected}"));
    }
    let marker = event("failed", &"🦀".repeat(3000)).footer_only_marker_content();
    let marker = visible(&marker);
    assert!(marker.starts_with("-# ❌ "));
    assert_eq!(marker.lines().count(), 1);
    assert!(marker.chars().count() <= 603);
    assert!(marker.encode_utf16().count() <= 2000);
}

#[test]
fn completed_command_shows_its_description_or_only_its_program() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    store_background_calls(root.path(), 4912);
    let title = |tool: &str, command: &str, named: bool| {
        let raw = format!(
            "<task-notification><task-id>fixture</task-id><tool-use-id>{tool}</tool-use-id><status>completed</status><summary>Background command \"{command}\" completed (exit code 0)</summary><result>done</result></task-notification>"
        );
        let event = TaskCardEvent::from_task_prompt(4912, "claude", "fixture", &raw);
        let event = if named { event.named() } else { event };
        [event.footer_only_marker_content(), event.payload.render(1)]
            .map(|content| visible(&content).into_owned())
    };
    let path = "/fixtures/private/bin/git status /fixtures/work";
    let secret = format!("{}=fixture cargo test /fixtures/work", "API_KEY");
    let mut wrong = Vec::new();
    for (tool, command, named, expected) in [
        ("own", path, true, "빌드"),
        ("lost", path, true, "git"),
        (
            "lost",
            "cd /fixtures/work &amp;&amp; cargo test",
            true,
            "cargo",
        ),
        (
            "lost",
            "RUST_LOG=info /usr/bin/cargo test 2>&amp;1 | tail",
            true,
            "cargo",
        ),
        ("lost", r"C:\fixtures\bin\git status", true, "git"),
        (
            "lost",
            "/fixtures/private/run.sh",
            true,
            BACKGROUND_COMMAND_LABEL,
        ),
        ("lost", secret.as_str(), true, BACKGROUND_COMMAND_LABEL),
        ("lost", "Check CI / PR 3392", false, "Check CI / PR 3392"),
    ] {
        let shown = title(tool, command, named);
        let expected = [
            format!("-# ✅ 완료 · {expected}"),
            format!("### 작업 집계\n완료 · {expected}\n> done"),
        ];
        if shown != expected {
            wrong.push((command.to_owned(), shown));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[derive(Default)]
struct FakeTransport {
    by_nonce: Mutex<HashMap<String, u64>>,
    content_hash_by_nonce: Mutex<HashMap<String, String>>,
    next_message_id: AtomicU64,
    physical_posts: AtomicUsize,
    post_calls: AtomicUsize,
    edit_calls: AtomicUsize,
    reconcile_calls: AtomicUsize,
    fail_next_post_after_commit: AtomicBool,
}

impl FakeTransport {
    fn new() -> Self {
        Self {
            next_message_id: AtomicU64::new(9_000),
            ..Default::default()
        }
    }
}

impl TaskCardTransport for FakeTransport {
    async fn post_card(
        &self,
        _bot: &CardBot,
        _channel_id: u64,
        content: &str,
        nonce: &str,
        _status: Option<&'static str>,
    ) -> Result<u64, TaskCardTransportError> {
        self.post_calls.fetch_add(1, Ordering::AcqRel);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let (message_id, inserted) = {
            let mut messages = self.by_nonce.lock().expect("fake nonce map");
            match messages.entry(nonce.to_string()) {
                std::collections::hash_map::Entry::Occupied(entry) => (*entry.get(), false),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    self.physical_posts.fetch_add(1, Ordering::AcqRel);
                    let message_id = self.next_message_id.fetch_add(1, Ordering::AcqRel);
                    entry.insert(message_id);
                    (message_id, true)
                }
            }
        };
        if inserted {
            self.content_hash_by_nonce
                .lock()
                .expect("fake card content hashes")
                .insert(nonce.to_string(), content_hash(content));
        }
        if self
            .fail_next_post_after_commit
            .swap(false, Ordering::AcqRel)
        {
            return Err(TaskCardTransportError::Transient(
                "ambiguous response after Discord commit".to_string(),
            ));
        }
        Ok(message_id)
    }

    async fn delete_card(
        &self,
        _bot: &CardBot,
        _channel: u64,
        _message_id: u64,
    ) -> Result<(), TaskCardTransportError> {
        panic!("unexpected task card removal")
    }

    async fn reconcile_card_post(
        &self,
        _bot: &CardBot,
        _channel_id: u64,
        nonce: &str,
        expected_content_hash: &str,
        _post_started_at: chrono::DateTime<chrono::Utc>,
    ) -> CardPostReconcile {
        self.reconcile_calls.fetch_add(1, Ordering::AcqRel);
        let message_id = self
            .by_nonce
            .lock()
            .expect("fake nonce map")
            .get(nonce)
            .copied();
        let actual_hash = self
            .content_hash_by_nonce
            .lock()
            .expect("fake card content hashes")
            .get(nonce)
            .cloned();
        match (message_id, actual_hash) {
            (Some(message_id), Some(actual_hash)) if actual_hash == expected_content_hash => {
                CardPostReconcile::Found(message_id)
            }
            (Some(_), Some(_)) => CardPostReconcile::Ambiguous(
                "fake history found the card nonce with different content".into(),
            ),
            _ => CardPostReconcile::Ambiguous(
                "fake history cannot disprove card POST-then-delete".into(),
            ),
        }
    }

    async fn edit_card(
        &self,
        _bot: &CardBot,
        _channel_id: u64,
        _message_id: u64,
        _content: &str,
        _status: Option<&'static str>,
    ) -> Result<(), TaskCardTransportError> {
        self.edit_calls.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

fn clients() -> CardDeliveryClients {
    CardDeliveryClients::new([CardBot::new("notify")])
}

fn event(task_id: &str) -> TaskCardEvent {
    TaskCardEvent::from_task_prompt(
        44_055,
        "claude",
        "AgentDesk-claude-4055",
        &format!(
            "<task-notification><task-id>{task_id}</task-id><tool-use-id>toolu-{task_id}</tool-use-id><status>completed</status><summary>Background command \"CI\" completed</summary><result>done</result></task-notification>"
        ),
    )
}

fn sourced_event(
    session_key: &str,
    source_event_id: &str,
    task_id: &str,
    result: &str,
) -> TaskCardEvent {
    TaskCardEvent::from_task_prompt_with_source_event_id(
        44_295,
        "claude",
        session_key,
        &format!(
            "<task-notification><task-id>{task_id}</task-id><status>completed</status><summary>Agent completed</summary><result>{result}</result></task-notification>"
        ),
        Some(source_event_id),
    )
}

fn summary_event(session_key: &str, task_id: &str) -> TaskCardEvent {
    TaskCardEvent::from_task_prompt(
        44_295,
        "claude",
        session_key,
        &format!(
            "<task-notification><task-id>{task_id}</task-id><status>completed</status><summary>Agent completed</summary></task-notification>"
        ),
    )
}

#[tokio::test]
async fn pane_first_then_uuid_replay_backfills_semantic_delivery_pg() {
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_task_card_pane_uuid_replay_4295",
        "pane-first task card replay fingerprint backfill",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    let clients = clients();
    let task_id = "pane-first-task";
    let first_event = TaskCardEvent::from_task_prompt(
        44_295,
        "claude",
        "AgentDesk-claude-4295-pane-first",
        &format!(
            "<task-notification><task-id>{task_id}</task-id><status>completed</status><summary>Agent completed</summary><result>pane terminal payload</result></task-notification>"
        ),
    );
    let first_transport = FakeTransport::new();
    let first = ensure_card(Some(&pool), &clients, &first_transport, &first_event)
        .await
        .expect("pane observation card without entry id");
    assert_eq!(first_transport.physical_posts.load(Ordering::Acquire), 1);

    sqlx::query(
        "UPDATE task_notification_card_state
         SET created_at = NOW() - INTERVAL '12 hours',
             updated_at = NOW() - INTERVAL '12 hours'
         WHERE discord_message_id = $1",
    )
    .bind(i64::try_from(first.message_id).expect("message id"))
    .execute(&pool)
    .await
    .expect("age pane-delivered card");
    sqlx::query(
        "UPDATE task_notification_terminal_delivery
         SET delivered_at = NOW() - INTERVAL '12 hours'
         WHERE discord_message_id = $1",
    )
    .bind(i64::try_from(first.message_id).expect("message id"))
    .execute(&pool)
    .await
    .expect("age pane terminal delivery");
    pool.close().await;

    let restarted_pool = pg_db.connect_and_migrate().await;
    let replay_transport = FakeTransport::new();
    let replay = sourced_event(
        "AgentDesk-claude-4295-pane-after-restart",
        "pane-entry-uuid-after-offset-reset",
        task_id,
        "pane terminal payload",
    );
    let replay_outcome = ensure_card(Some(&restarted_pool), &clients, &replay_transport, &replay)
        .await
        .expect("uuid replay resolves fp-less semantic delivery");

    assert_eq!(
        replay_transport.physical_posts.load(Ordering::Acquire),
        0,
        "semantic delivery fallback must suppress pane-first replay"
    );
    assert_eq!(replay_outcome.disposition, CardDisposition::Existing);
    assert_eq!(replay_outcome.message_id, first.message_id);
    let stored_fingerprint: Option<String> = sqlx::query_scalar(
        "SELECT terminal_delivery_fingerprint
         FROM task_notification_card_state
         WHERE discord_message_id = $1",
    )
    .bind(i64::try_from(first.message_id).expect("message id"))
    .fetch_one(&restarted_pool)
    .await
    .expect("load backfilled semantic fingerprint");
    assert_eq!(
        stored_fingerprint,
        replay.scope.terminal_delivery_fingerprint
    );
    pg_db.drop().await;
}

#[tokio::test]
async fn summary_first_edit_then_new_completion_preserves_original_replay_hash_pg() {
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_task_card_promotion_edit_replay_4295",
        "summary-first edited task card replay hash",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    let clients =
        CardDeliveryClients::new([CardBot::new("notify"), CardBot::new("provider:claude")]);
    let transport = FakeTransport::new();
    let session_key = "AgentDesk-claude-4295-promotion-edit-replay";
    let task_id = "promotion-edit-replay-task";
    let summary = summary_event(session_key, task_id);
    let original_content = summary.payload.render(1);
    let first = ensure_card(Some(&pool), &clients, &transport, &summary)
        .await
        .expect("summary-first card without source fingerprint");
    assert_eq!(first.bot_key, "provider:claude");

    let edited = TaskCardEvent::from_task_prompt(
        44_295,
        "claude",
        session_key,
        &format!(
            "<task-notification><task-id>{task_id}</task-id><status>completed</status><summary>Agent completed with later pane detail</summary></task-notification>"
        ),
    );
    let edited_outcome = ensure_card(Some(&pool), &clients, &transport, &edited)
        .await
        .expect("fingerprint-less duplicate edits the summary card");
    assert_eq!(edited_outcome.disposition, CardDisposition::Edited);
    assert_eq!(edited_outcome.message_id, first.message_id);
    assert_eq!(edited_outcome.bot_key, "provider:claude");
    assert_eq!(transport.edit_calls.load(Ordering::Acquire), 1);
    assert_ne!(edited.payload.render(2), original_content);

    let followup = sourced_event(
        session_key,
        "promotion-edit-followup-entry",
        task_id,
        "genuine later completion",
    );
    ensure_card(Some(&pool), &clients, &transport, &followup)
        .await
        .expect("new source-bound completion");
    assert_eq!(transport.physical_posts.load(Ordering::Acquire), 2);
    pool.close().await;

    let restarted_pool = pg_db.connect_and_migrate().await;
    let replay = TaskCardEvent::from_task_prompt_with_source_event_id(
        44_295,
        "claude",
        "AgentDesk-claude-4295-promotion-edit-restarted",
        &format!(
            "<task-notification><task-id>{task_id}</task-id><status>completed</status><summary>Agent completed</summary></task-notification>"
        ),
        Some("promotion-edit-original-entry-replay"),
    );
    assert_eq!(replay.payload.render(1), original_content);
    let replay_transport = FakeTransport::new();
    let replay_outcome = ensure_card(Some(&restarted_pool), &clients, &replay_transport, &replay)
        .await
        .expect("original source entry replay after restart");

    assert_eq!(replay_outcome.disposition, CardDisposition::Existing);
    assert_eq!(replay_outcome.message_id, first.message_id);
    assert_eq!(
        replay_transport.physical_posts.load(Ordering::Acquire),
        0,
        "the first-delivered hash must survive edits and later completions"
    );
    pg_db.drop().await;
}

#[tokio::test]
async fn durable_terminal_identity_suppresses_restart_compaction_exact_replay_pg() {
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_task_card_exact_replay_4295",
        "task card restart compaction exact replay guard",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    let clients = clients();
    let source_event_id = "af4848f5-source-entry";
    let first_event = sourced_event(
        "AgentDesk-claude-4295-before-restart",
        source_event_id,
        "af4848f5",
        "original terminal payload",
    );
    let first_transport = FakeTransport::new();
    let first = ensure_card(Some(&pool), &clients, &first_transport, &first_event)
        .await
        .expect("first terminal card");
    assert_eq!(first_transport.physical_posts.load(Ordering::Acquire), 1);

    sqlx::query(
        "UPDATE task_notification_card_state
         SET created_at = NOW() - INTERVAL '12 hours',
             updated_at = NOW() - INTERVAL '12 hours'
         WHERE discord_message_id = $1",
    )
    .bind(i64::try_from(first.message_id).expect("message id"))
    .execute(&pool)
    .await
    .expect("age delivered card past the former one-hour dedupe window");
    pool.close().await;

    let restarted_pool = pg_db.connect_and_migrate().await;
    let replay_event = sourced_event(
        "AgentDesk-claude-4295-after-compact-offset-reset",
        source_event_id,
        "af4848f5",
        "original terminal payload",
    );
    let restarted_transport = FakeTransport::new();
    let replay = ensure_card(
        Some(&restarted_pool),
        &clients,
        &restarted_transport,
        &replay_event,
    )
    .await
    .expect("durable replay lookup");

    assert_eq!(replay.disposition, CardDisposition::Existing);
    assert_eq!(replay.message_id, first.message_id);
    assert_eq!(
        restarted_transport.physical_posts.load(Ordering::Acquire),
        0,
        "restart + 12h + compact-offset-reset exact replay must issue zero POSTs"
    );
    pg_db.drop().await;
}

#[tokio::test]
async fn concurrent_new_completions_advance_distinct_revisions_and_nonces_pg() {
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_task_card_concurrent_followup_4295",
        "concurrent new terminal completions use distinct nonces",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    let clients = clients();
    let transport = Arc::new(FakeTransport::new());
    let session_key = "AgentDesk-claude-4295-concurrent-followup";
    let task_id = "concurrent-followup-task";
    let original = sourced_event(
        session_key,
        "concurrent-followup-original",
        task_id,
        "original completion",
    );
    ensure_card(Some(&pool), &clients, transport.as_ref(), &original)
        .await
        .expect("original completion card");

    let left_event = sourced_event(
        session_key,
        "concurrent-followup-left",
        task_id,
        "left completion",
    );
    let right_event = sourced_event(
        session_key,
        "concurrent-followup-right",
        task_id,
        "right completion",
    );
    store::tests::install_new_terminal_claim_race_hook(left_event.event_key());
    let (left, right) = tokio::join!(
        ensure_card(Some(&pool), &clients, transport.as_ref(), &left_event,),
        ensure_card(Some(&pool), &clients, transport.as_ref(), &right_event,),
    );
    let left = left.expect("left concurrent completion");
    let right = right.expect("right concurrent completion");

    assert_ne!(left.message_id, right.message_id);
    assert_eq!(
        transport.physical_posts.load(Ordering::Acquire),
        3,
        "each distinct completion must cross Discord with a distinct nonce"
    );
    let revisions: Vec<i32> = sqlx::query_scalar(
        "SELECT revision FROM task_notification_card_state
         WHERE channel_id = $1 AND provider = $2 AND event_key = $3",
    )
    .bind(i64::try_from(original.scope.channel_id).expect("channel id"))
    .bind(&original.scope.provider)
    .bind(original.event_key())
    .fetch_all(&pool)
    .await
    .expect("load final task card revision");
    assert_eq!(revisions, vec![3]);
    assert_eq!(
        transport.by_nonce.lock().expect("fake nonce map").len(),
        3,
        "revision CAS must force the stale writer to derive a fresh nonce"
    );
    pg_db.drop().await;
}

#[test]
fn fully_unkeyed_task_event_cannot_be_deferred_to_footer() {
    let event = TaskCardEvent::from_task_prompt(
        44_055,
        "claude",
        "AgentDesk-claude-4055",
        "<task-notification><status>completed</status><summary>unkeyed work</summary></task-notification>",
    );
    assert!(!event.supports_footer_deferral());
    assert!(event.scope.event_key.starts_with("payload:"));
}

#[test]
fn subagent_agent_path_is_ignored_and_never_enters_identity() {
    for raw in [
        r#"<subagent_notification>{"agent_path":"/private/secret/agent-42","status":{"completed":"done"}}</subagent_notification>"#,
        r#"<subagent_notification>{"agent_path":"/private/secret/malformed-agent",broken}</subagent_notification>"#,
    ] {
        let event = TaskCardEvent::from_subagent_prompt(1, "codex", "session", raw);
        assert!(!event.scope.event_key.contains("/private/secret"));
        let card = event.payload.render(1);
        assert!(!card.is_empty() && !card.contains("/private/secret"));
    }
}

#[tokio::test]
async fn resumed_card_nonce_keeps_the_payload_that_crossed_the_post_boundary_pg() {
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_task_card_payload_drift_4446",
        "task card nonce payload must stay immutable after POST begins",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    let transport = FakeTransport::new();
    transport
        .fail_next_post_after_commit
        .store(true, Ordering::Release);
    let clients = clients();
    let original = event("payload-drift");
    let changed = TaskCardEvent::from_task_prompt(
        original.scope.channel_id,
        &original.scope.provider,
        &original.scope.session_key,
        "<task-notification><task-id>payload-drift</task-id><tool-use-id>toolu-payload-drift</tool-use-id><status>completed</status><summary>changed summary</summary><result>changed result</result></task-notification>",
    );
    assert_eq!(original.scope.event_key, changed.scope.event_key);
    let original_content = original.payload.render(1);
    assert!(
        ensure_card(Some(&pool), &clients, &transport, &original,)
            .await
            .is_err()
    );

    let recovered = ensure_card(Some(&pool), &clients, &transport, &changed)
        .await
        .expect("same nonce resumes the original payload");
    assert!(recovered.message_id > 0);
    assert_eq!(transport.physical_posts.load(Ordering::Acquire), 1);
    let persisted: String = sqlx::query_scalar(
        "SELECT rendered_content FROM task_notification_card_state
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4",
    )
    .bind(i64::try_from(original.scope.channel_id).expect("channel id"))
    .bind(&original.scope.provider)
    .bind(&original.scope.session_key)
    .bind(&original.scope.event_key)
    .fetch_one(&pool)
    .await
    .expect("load persisted card payload");
    assert_eq!(persisted, original_content);
    let nonce = stable_nonce(&original.scope, 1);
    assert_eq!(
        transport
            .content_hash_by_nonce
            .lock()
            .expect("fake card content hashes")
            .get(&nonce)
            .cloned(),
        Some(content_hash(&original_content)),
        "Discord's original nonce payload must agree with durable state"
    );
}

#[tokio::test]
async fn missing_pool_refuses_task_card_without_post() {
    let transport = FakeTransport::new();
    let result = ensure_card(None, &clients(), &transport, &event("missing-pool")).await;
    assert_eq!(transport.post_calls.load(Ordering::Acquire), 0);
    assert_eq!(transport.edit_calls.load(Ordering::Acquire), 0);
    assert!(
        matches!(result, Err(CardEnsureError::Store(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn unavailable_pinned_bot_releases_lease_for_immediate_retry_pg() {
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_task_card_pinned_bot_retry",
        "task card pinned bot lease release",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    for (case, posted) in [("posted", true), ("never-posted", false)] {
        let transport = FakeTransport::new();
        let notify_clients = clients();
        let event = event(&format!("pinned-bot-retry-{case}"));
        if posted {
            ensure_card(Some(&pool), &notify_clients, &transport, &event)
                .await
                .expect("first body card");
        } else {
            let content = event.payload.render(1);
            let claim = store::claim_card_pg(
                &pool,
                &event.scope,
                "notify",
                &content,
                &content_hash(&content),
            )
            .await
            .expect("claim the original notify body card before its POST");
            let CardClaim::Owned(claim) = claim else {
                panic!("an isolated unposted body fixture must own its lease: {claim:?}");
            };
            store::mark_failure(&pool, &claim, "fixture never crossed the POST boundary")
                .await
                .expect("release only the original fixture lease for immediate retry");
        }

        let provider_only = CardDeliveryClients::new([CardBot::new("provider:claude")]);
        let post_calls = transport.post_calls.load(Ordering::Acquire);
        assert!(
            ensure_card(Some(&pool), &provider_only, &transport, &event,)
                .await
                .is_err(),
            "{case}: an existing body card must keep its original notify authority"
        );
        assert_eq!(transport.post_calls.load(Ordering::Acquire), post_calls);
        ensure_card(Some(&pool), &notify_clients, &transport, &event)
            .await
            .expect("pinned bot can retry without waiting for stale lease expiry");
        assert_eq!(transport.physical_posts.load(Ordering::Acquire), 1);
        assert_eq!(
            transport.edit_calls.load(Ordering::Acquire),
            usize::from(posted)
        );
    }

    let transport = FakeTransport::new();
    let event = event("pinned-body-provider-before-notify-available");
    let content = event.payload.render(1);
    let claim = store::claim_card_pg(
        &pool,
        &event.scope,
        "provider:claude",
        &content,
        &content_hash(&content),
    )
    .await
    .expect("claim a body card when only its provider bot was available");
    let CardClaim::Owned(claim) = claim else {
        panic!("the isolated provider-pinned body must own its first lease: {claim:?}");
    };
    store::mark_failure(&pool, &claim, "fixture never crossed the POST boundary")
        .await
        .expect("release the provider-pinned body before notify becomes available");
    let both = CardDeliveryClients::new([CardBot::new("notify"), CardBot::new("provider:claude")]);
    let created = ensure_card(Some(&pool), &both, &transport, &event)
        .await
        .expect("the available pinned body bot must send without legacy reconciliation");
    assert_eq!(created.bot_key, "provider:claude");
    assert_eq!(created.disposition, CardDisposition::Created);
    assert_eq!(transport.physical_posts.load(Ordering::Acquire), 1);
    assert_eq!(transport.post_calls.load(Ordering::Acquire), 1);
    assert_eq!(transport.edit_calls.load(Ordering::Acquire), 0);
    assert_eq!(transport.reconcile_calls.load(Ordering::Acquire), 0);
    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test]
async fn concurrent_ensure_card_unique_winner_pg() {
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_task_card_4055",
        "task notification card concurrency",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    let transport = Arc::new(FakeTransport::new());
    let clients = clients();
    let event = event("postgres-concurrent");
    let (left, right) = tokio::join!(
        ensure_card(Some(&pool), &clients, transport.as_ref(), &event,),
        ensure_card(Some(&pool), &clients, transport.as_ref(), &event,),
    );
    assert_eq!(
        left.expect("left").message_id,
        right.expect("right").message_id
    );
    assert_eq!(
        transport.post_calls.load(Ordering::Acquire),
        1,
        "PG uniqueness must elect one Discord create-attempt owner"
    );
    assert_eq!(transport.physical_posts.load(Ordering::Acquire), 1);
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_notification_card_state")
        .fetch_one(&pool)
        .await
        .expect("task card row count");
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn bigint_update_count_above_u32_max_remains_claimable_pg() {
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_task_card_bigint_4055",
        "task notification card bigint update count",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    let transport = FakeTransport::new();
    let clients = clients();
    let event = event("postgres-bigint-update-count");
    ensure_card(Some(&pool), &clients, &transport, &event)
        .await
        .expect("first card");

    let u32_boundary = i64::from(u32::MAX);
    sqlx::query(
        "UPDATE task_notification_card_state
         SET update_count = $5, lease_owner = NULL, lease_expires_at = NULL
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4",
    )
    .bind(i64::try_from(event.scope.channel_id).expect("test channel id"))
    .bind(&event.scope.provider)
    .bind(&event.scope.session_key)
    .bind(&event.scope.event_key)
    .bind(u32_boundary)
    .execute(&pool)
    .await
    .expect("seed BIGINT update count at the u32 boundary");

    let edited = ensure_card(Some(&pool), &clients, &transport, &event)
        .await
        .expect("BIGINT count above u32::MAX remains claimable");
    assert_eq!(edited.disposition, CardDisposition::Edited);
    assert_eq!(transport.edit_calls.load(Ordering::Acquire), 1);

    let stored_count: i64 = sqlx::query_scalar(
        "SELECT update_count FROM task_notification_card_state
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4",
    )
    .bind(i64::try_from(event.scope.channel_id).expect("test channel id"))
    .bind(&event.scope.provider)
    .bind(&event.scope.session_key)
    .bind(&event.scope.event_key)
    .fetch_one(&pool)
    .await
    .expect("load BIGINT update count after edit");
    assert_eq!(stored_count, u32_boundary + 1);
}

#[tokio::test]
async fn old_restart_after_card_post_reconciles_history_without_nonce_replay_pg() {
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_task_card_restart_4055",
        "task notification card old restart history recovery",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    let transport = FakeTransport::new();
    let clients = clients();
    let event = event("postgres-restart");
    let seed = event.payload.render(1);
    let claim = store::claim_card_pg(&pool, &event.scope, "notify", &seed, &content_hash(&seed))
        .await
        .expect("claim before simulated crash");
    let CardClaim::Owned(claimed) = claim else {
        panic!("first worker must own the post lease");
    };
    let boundary = store::begin_card_post(&pool, &claimed)
        .await
        .expect("persist card POST boundary before Discord call");
    assert!(!boundary.resumed);
    let bot = clients.by_key("notify").expect("notify test bot");
    let original_id = transport
        .post_card(
            bot,
            event.scope.channel_id,
            &seed,
            &claimed.discord_nonce,
            event.payload.card_status(),
        )
        .await
        .expect("Discord accepted create before worker crash");
    sqlx::query(
        "UPDATE task_notification_card_state
         SET lease_expires_at = NOW() - INTERVAL '1 second',
             post_started_at = NOW() - INTERVAL '10 minutes'
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4",
    )
    .bind(i64::try_from(event.scope.channel_id).expect("test channel id"))
    .bind(&event.scope.provider)
    .bind(&event.scope.session_key)
    .bind(&event.scope.event_key)
    .execute(&pool)
    .await
    .expect("expire crashed worker lease");

    let recovered = ensure_card(Some(&pool), &clients, &transport, &event)
        .await
        .expect("old stale lease reconciles Discord history without nonce replay");
    assert_eq!(recovered.message_id, original_id);
    assert_eq!(
        transport.post_calls.load(Ordering::Acquire),
        1,
        "POST outside the bounded nonce window must reconcile history instead of replaying"
    );
    assert_eq!(transport.physical_posts.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn old_card_post_boundary_without_history_fails_closed_without_repost_pg() {
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_task_card_old_ambiguous_4055",
        "old task card POST boundary without history proof",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    let transport = FakeTransport::new();
    let clients = clients();
    let event = event("postgres-old-ambiguous-card");
    let seed = event.payload.render(1);
    let claim = store::claim_card_pg(&pool, &event.scope, "notify", &seed, &content_hash(&seed))
        .await
        .expect("claim card before ambiguous boundary");
    let CardClaim::Owned(claimed) = claim else {
        panic!("first worker must own the post lease");
    };
    store::begin_card_post(&pool, &claimed)
        .await
        .expect("persist ambiguous network boundary");
    sqlx::query(
        "UPDATE task_notification_card_state
         SET lease_expires_at = NOW() - INTERVAL '1 second',
             post_started_at = NOW() - INTERVAL '10 minutes'
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4",
    )
    .bind(i64::try_from(event.scope.channel_id).expect("test channel id"))
    .bind(&event.scope.provider)
    .bind(&event.scope.session_key)
    .bind(&event.scope.event_key)
    .execute(&pool)
    .await
    .expect("age ambiguous card boundary");

    let result = ensure_card(Some(&pool), &clients, &transport, &event).await;
    assert!(matches!(result, Err(CardEnsureError::Ambiguous(_))));
    assert_eq!(transport.post_calls.load(Ordering::Acquire), 0);
    let persisted_boundary: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT post_started_at FROM task_notification_card_state
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4",
    )
    .bind(i64::try_from(event.scope.channel_id).expect("test channel id"))
    .bind(&event.scope.provider)
    .bind(&event.scope.session_key)
    .bind(&event.scope.event_key)
    .fetch_one(&pool)
    .await
    .expect("load quarantined card boundary");
    assert!(persisted_boundary.is_some());
    sqlx::query(
        "UPDATE task_notification_card_state
         SET updated_at = NOW() - INTERVAL '8 days'
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4",
    )
    .bind(i64::try_from(event.scope.channel_id).expect("test channel id"))
    .bind(&event.scope.provider)
    .bind(&event.scope.session_key)
    .bind(&event.scope.event_key)
    .execute(&pool)
    .await
    .expect("age quarantined card row");
    store::tests::cleanup_old_rows_pg_checked(&pool)
        .await
        .expect("run bounded retention cleanup");
    let retained: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM task_notification_card_state
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4",
    )
    .bind(i64::try_from(event.scope.channel_id).expect("test channel id"))
    .bind(&event.scope.provider)
    .bind(&event.scope.session_key)
    .bind(&event.scope.event_key)
    .fetch_one(&pool)
    .await
    .expect("count quarantined card row");
    assert_eq!(
        retained, 1,
        "ambiguous POST authority must outlive ordinary retention cleanup"
    );
}

#[tokio::test]
async fn task_inline_and_completion_payloads_reach_discord_in_their_own_format() {
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    let mock = MockDiscord::start().await;
    let bot = CardBot::new("notify");
    let (_, transport) = super::gateway::DiscordTaskCardTransport::new(
        make_shared_data_for_tests(),
        [(bot.clone(), mock.http.clone())],
    );
    let task = |summary: &str, status: &str, detail: &str| {
        TaskCardEvent::from_task_prompt(
        4_912,"claude","fixture",
        &format!("<task-notification><task-id>t</task-id><status>{status}</status><summary>{summary}</summary>{detail}</task-notification>")
    ).payload
    };
    for (channel, payload, color) in [
        (
            7_340_971,
            task("Monitor event: feed", "completed", "<result>ok</result>"),
            None,
        ),
        (7_340_972, task("build", "completed", ""), None),
        (
            7_340_973,
            task("build", "killed", "<result>done</result>"),
            Some(0x95A5A6),
        ),
        (
            7_340_974,
            TaskCardPayload::Subagent("❌ Subagent failed\n> err".into()),
            Some(0xE74C3C),
        ),
        (
            7_340_975,
            TaskCardPayload::Subagent("✅ Subagent completed\n> done".into()),
            Some(0x2ECC71),
        ),
    ] {
        let status = payload.card_status();
        let content = payload.render(1);
        let nonce = format!("task-{channel}");
        let message = transport
            .post_card(&bot, channel, &content, &nonce, status)
            .await
            .unwrap();
        transport
            .edit_card(&bot, channel, message, &content, status)
            .await
            .unwrap();
        let calls = mock.successful_requests_for(channel);
        assert_eq!(calls.len(), 2, "{calls:?}");
        for call in calls {
            let body: serde_json::Value =
                serde_json::from_str(&call[call.find('{').unwrap()..]).unwrap();
            if let Some(color) = color {
                let card = &body["components"][0];
                assert_eq!(card["type"], 17);
                assert_eq!(card["accent_color"], color);
                assert_eq!(card["components"][0]["content"], content);
            } else {
                assert_eq!(body["content"], content);
                assert!(body["components"].is_null());
            }
        }
    }
}
