//! The admitted-kind restart terminal: which rows it takes, what each kind shows, and that each
//! refused or unconfirmed step keeps the row.
use super::*;
use crate::services::session_host;

const CHANNEL: u64 = 1_479_671_301_387_170_000;
const NONCE: &str = "nonce-restart-kind";

/// A change applied to a row.
type Edit = fn(&mut inflight::InflightTurnState);

/// A prior process's admitted Aborted on a Herdr pane, saved under a fresh test root.
struct Fixture {
    root: tempfile::TempDir,
    _env: crate::config::test_env::TestEnvVarGuard,
    provider: ProviderKind,
    row: inflight::InflightTurnState,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::set_agentdesk_root_for_test(root.path());
        let provider = ProviderKind::Claude;
        let name = provider.build_tmux_session_name(&format!("restart-kind-{tag}"));
        let marker = session_host::session_temp_path(&name, "host_kind");
        std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, "herdr").unwrap();
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            CHANNEL,
            None,
            1,
            2,
            3,
            "restart kind".to_string(),
            None,
            Some(name),
            None,
            None,
            0,
        );
        row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
        row.born_generation = 0;
        row.turn_nonce = Some(NONCE.to_string());
        row.tui_terminal_kind = Some(NativeTerminalKind::Aborted);
        row.full_response = "stored answer".to_string();
        Self {
            root,
            _env: env,
            provider,
            row,
        }
    }

    /// Saves `row` and returns it as the loader reads it back.
    fn persist(&self, row: &inflight::InflightTurnState) -> inflight::InflightTurnState {
        inflight::save_inflight_state(row).unwrap();
        inflight::load_inflight_state(&self.provider, CHANNEL).unwrap()
    }

    fn path(&self) -> std::path::PathBuf {
        inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &self.provider,
            CHANNEL,
        )
    }

    /// Rewrites the durable row in place, keeping its save generation.
    fn overwrite(&self, row: &inflight::InflightTurnState) {
        std::fs::write(self.path(), serde_json::to_vec(row).unwrap()).unwrap();
    }

    fn durable(&self) -> Option<inflight::InflightTurnState> {
        inflight::load_inflight_state(&self.provider, CHANNEL)
    }

    fn terminal(&self, row: &inflight::InflightTurnState) -> AdmittedRestartTerminal {
        admitted(&self.provider, row).expect("an admitted restart terminal")
    }
}

fn dead_http() -> Arc<serenity::Http> {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(format!("http://{address}"))
            .ratelimiter_disabled(true)
            .build(),
    )
}

/// An Aborted shows only the stop notice; a Completed shows its stored body, never a later answer
/// in the transcript, and without one it shows nothing.
#[test]
fn each_kind_shows_only_its_own_terminal() {
    let fixture = Fixture::new("delivery");
    let provider = &fixture.provider;
    let transcript = fixture.root.path().join("t.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"successor answer\"}\n",
    )
    .unwrap();
    let mut row = fixture.row.clone();
    row.output_path = Some(transcript.display().to_string());
    let aborted = fixture.terminal(&row);
    assert_eq!(
        aborted.delivery(provider, &row).as_deref(),
        Some(ADMITTED_ABORT_NOTICE)
    );
    row.tui_terminal_kind = Some(NativeTerminalKind::Completed);
    let completed = fixture.terminal(&row);
    let shown = completed.delivery(provider, &row).unwrap();
    assert!(
        shown.contains("stored answer") && !shown.contains("successor"),
        "{shown}"
    );
    row.full_response.clear();
    assert_eq!(completed.delivery(provider, &row), None);
}

/// A refused delivery is not a settlement; the next boot's delivery settles the same row.
#[tokio::test(flavor = "current_thread")]
async fn an_undelivered_terminal_stays_until_a_later_boot_delivers_it() {
    let fixture = Fixture::new("retry");
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let row = fixture.persist(&fixture.row);
    let shared = crate::services::discord::make_shared_data_for_tests();
    let outcome = fixture
        .terminal(&row)
        .settle(&dead_http(), &shared, &row)
        .await;
    assert_eq!(outcome, AdmittedRestart::Retained);
    let kept = fixture.durable().expect("the row stays");
    assert!(!kept.terminal_delivery_committed);
    assert_eq!(kept.tui_terminal_kind, Some(NativeTerminalKind::Aborted));
    assert_eq!(
        kept.recovery_relay_attempts,
        row.recovery_relay_attempts + 1
    );

    let discord = super::o_cut_recorder::start(CHANNEL).await;
    let outcome = fixture
        .terminal(&kept)
        .settle(&discord.http, &shared, &kept)
        .await;
    assert_eq!(outcome, AdmittedRestart::Settled);
    assert!(fixture.durable().is_none());
    assert!(
        discord
            .contents()
            .iter()
            .any(|c| c.contains(ADMITTED_ABORT_NOTICE))
    );
}

/// An un-adopted TUI Completed whose answer equals the stop notice shows only the neutral
/// notice, never claims that answer or moves its cursor, and still settles and frees the queue.
#[tokio::test(flavor = "current_thread")]
async fn an_unadopted_completed_settles_without_its_body_and_frees_the_queue() {
    use super::herdr_row_end::owner::restarted_herdr_hold;
    let fixture = Fixture::new("w31-completed");
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let mut row = fixture.row.clone();
    row.tui_terminal_kind = Some(NativeTerminalKind::Completed);
    row.full_response = ADMITTED_ABORT_NOTICE.to_string();
    let row = fixture.persist(&row);
    let (provider, current) = (
        &fixture.provider,
        super::runtime_store::process_generation(),
    );
    assert!(restarted_herdr_hold(provider, CHANNEL, current).is_some());
    let discord = super::o_cut_recorder::start(CHANNEL).await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let committed = Arc::new(std::sync::Mutex::new(None));
    let seen = (committed.clone(), provider.clone());
    type Done = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
    test_hooks::set_before_cleanup(Box::new(move || -> Done {
        let row = inflight::load_inflight_state(&seen.1, CHANNEL);
        *seen.0.lock().unwrap() = row;
        Box::pin(async {})
    }));
    let outcome = fixture
        .terminal(&row)
        .settle(&discord.http, &shared, &row)
        .await;
    let acked = committed
        .lock()
        .unwrap()
        .take()
        .expect("the ack is durable");
    assert!(!acked.terminal_delivery_committed);
    assert_eq!(acked.response_sent_offset, row.response_sent_offset);
    let failed = crate::db::turns::TerminalOutcome::Failed;
    assert_eq!(
        acked.terminal_receipt.map(|stamp| stamp.outcome),
        Some(failed)
    );
    let record = super::super::outbound::delivery_record::delivery_record_path(provider, CHANNEL);
    assert!(record.is_none_or(|path| !path.exists()));
    assert_eq!(outcome, AdmittedRestart::Settled);
    assert!(fixture.durable().is_none());
    assert!(restarted_herdr_hold(provider, CHANNEL, current).is_none());
    let neutral = super::completion_delivery::RECOVERY_NEUTRAL_NOTICE.to_string();
    assert_eq!(discord.contents(), vec![neutral]);
}

/// An Aborted whose card is gone: the stop notice's replacement post records its anchor inside
/// the delivery commit, so the row still settles and frees the queue.
#[tokio::test(flavor = "current_thread")]
async fn an_aborted_whose_card_is_gone_settles_through_its_replacement_post() {
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
    use axum::http::Method;
    let fixture = Fixture::new("gone-card");
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let row = fixture.persist(&fixture.row);
    let discord = MockDiscord::start_with(Arc::new(|method: &Method, _: &str| match *method {
        Method::PATCH => Some((
            404,
            serde_json::json!({"message": "Unknown Message", "code": 10008}),
        )),
        Method::POST => Some((
            200,
            message_json(900_001, CHANNEL, 1, "", "2026-10-02T00:00:00+00:00"),
        )),
        _ => None,
    }))
    .await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let outcome = fixture
        .terminal(&row)
        .settle(&discord.http, &shared, &row)
        .await;
    let posted = discord.successful_requests_for(CHANNEL);
    assert!(
        posted
            .iter()
            .any(|r| r.starts_with("POST") && r.contains(ADMITTED_ABORT_NOTICE)),
        "{posted:?}"
    );
    assert_eq!(outcome, AdmittedRestart::Settled);
    assert!(fixture.durable().is_none());
}

/// Cleanup re-reads the row under its lock: a changed nonce or a current-generation row is kept.
#[tokio::test(flavor = "current_thread")]
async fn cleanup_keeps_a_row_that_is_no_longer_the_delivered_episode() {
    let fixture = Fixture::new("strict");
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let mut committed = fixture.row.clone();
    committed.terminal_delivery_committed = true;
    let committed = fixture.persist(&committed);
    let provider = &fixture.provider;
    let changes: [(&str, Edit); 9] = [
        ("no nonce", |row| row.turn_nonce = None),
        ("empty nonce", |row| row.turn_nonce = Some(String::new())),
        ("other nonce", |row| row.turn_nonce = Some("other".into())),
        ("current generation", |row| row.born_generation = 9),
        ("no kind", |row| row.tui_terminal_kind = None),
        ("other kind", |row| {
            row.tui_terminal_kind = Some(NativeTerminalKind::Completed)
        }),
        ("save generation", |row| row.save_generation += 1),
        ("anchor", |row| row.current_msg_id += 1),
        ("unacknowledged", |row| {
            row.terminal_delivery_committed = false
        }),
    ];
    for (case, change) in changes {
        let mut fresh = committed.clone();
        change(&mut fresh);
        fixture.overwrite(&fresh);
        // Unacknowledged on both sides: neither the snapshot nor the row recorded a delivery.
        let mut snapshot = committed.clone();
        snapshot.terminal_delivery_committed = fresh.terminal_delivery_committed;
        let outcome =
            inflight::clear_admitted_restart_terminal(provider, &snapshot, NONCE, 9, false);
        assert_ne!(outcome, inflight::GuardedClearOutcome::Cleared, "{case}");
        assert_eq!(
            std::fs::read(fixture.path()).ok(),
            Some(serde_json::to_vec(&fresh).unwrap()),
            "{case}"
        );
    }
    // The settle path, too: a nonce dropped after the snapshot keeps the row.
    fixture.overwrite(&committed);
    let terminal = fixture.terminal(&committed);
    let mut dropped = committed.clone();
    dropped.turn_nonce = None;
    let path = fixture.path();
    test_hooks::set_before_cleanup(Box::new(move || {
        Box::pin(async move {
            std::fs::write(path, serde_json::to_vec(&dropped).unwrap()).unwrap();
        })
    }));
    let shared = crate::services::discord::make_shared_data_for_tests();
    let outcome = terminal.settle(&dead_http(), &shared, &committed).await;
    assert_eq!(outcome, AdmittedRestart::Retained);
    assert!(
        fixture.durable().is_some(),
        "a nonce-less row is not this episode"
    );
    // O's variant keeps every episode check, the anchor's pin among them, in place of the ack.
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        CHANNEL,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    let mut owned = committed.clone();
    owned.terminal_delivery_committed = false;
    for (case, change) in changes
        .into_iter()
        .filter(|(case, _)| *case != "unacknowledged")
    {
        let mut fresh = owned.clone();
        change(&mut fresh);
        fixture.overwrite(&fresh);
        let outcome = inflight::clear_admitted_restart_terminal(provider, &owned, NONCE, 9, true);
        assert_ne!(outcome, inflight::GuardedClearOutcome::Cleared, "O {case}");
        let kept = std::fs::read(fixture.path()).ok();
        assert_eq!(kept, Some(serde_json::to_vec(&fresh).unwrap()), "O {case}");
    }
    fixture.overwrite(&owned);
    let outcome = inflight::clear_admitted_restart_terminal(provider, &owned, NONCE, 9, true);
    assert_eq!(
        outcome,
        inflight::GuardedClearOutcome::Cleared,
        "O's exact episode"
    );
    fixture.overwrite(&committed);
    let outcome = inflight::clear_admitted_restart_terminal(provider, &committed, NONCE, 9, false);
    assert_eq!(outcome, inflight::GuardedClearOutcome::Cleared);
}

#[tokio::test(flavor = "current_thread")]
async fn i7441b_herdr_admitted_completed_projects_actual_o_body_after_clear() {
    let fixture = Fixture::new("o-exact-delivery");
    let f = crate::services::discord::outbound::o_delivery_evidence::tests::Fixture::new(
        CHANNEL,
        ProviderKind::Claude,
        &["Herdr answer"],
    )
    .await;
    let (http, _http) = f.http().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        CHANNEL,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    let mut row = f.row.clone();
    row.born_generation = 0;
    row.tmux_session_name = fixture.row.tmux_session_name.clone();
    row.tui_terminal_kind = Some(NativeTerminalKind::Completed);
    let row = fixture.persist(&row);
    assert_eq!(
        fixture.terminal(&row).settle(&http, &shared, &row).await,
        AdmittedRestart::Settled
    );
    assert!(fixture.durable().is_none());
    super::super::outbound::completed_turn_ledger::o_pending::project(
        &shared,
        &ProviderKind::Claude,
        CHANNEL,
    )
    .await;
    assert!(
        super::super::outbound::completed_turn_ledger::settled_user_msg_ids(
            &ProviderKind::Claude,
            CHANNEL
        )
        .contains(&row.user_msg_id)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn terminal_error_herdr_restart_retries_then_resumes_failed_ack() {
    use crate::services::agent_protocol::{CodexTurnError, RuntimeHandoffKind};
    use crate::services::discord::make_shared_data_for_tests;

    let mut f = Fixture::new("quota");
    f.provider = ProviderKind::Codex;
    let kind = RuntimeHandoffKind::CodexTui;
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(CHANNEL, kind)]);
    let path = f.root.path().join("rollout.jsonl");
    let rollout = concat!(
        r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
        "\n",
        r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":null,"error":{"message":"You've hit your usage limit. Try again at Dec 13th, 2026 10:29 AM","codex_error_info":"usage_limit_exceeded"}}}"#,
        "\n"
    );
    std::fs::write(&path, rollout).unwrap();
    let terminal: serde_json::Value =
        serde_json::from_str(rollout.lines().last().unwrap()).unwrap();
    let error = &terminal["payload"]["error"];
    let mut row = f.row.clone();
    row.provider = f.provider.as_str().into();
    row.runtime_kind = Some(kind);
    row.tui_terminal_kind = Some(NativeTerminalKind::Completed);
    row.turn_start_offset = Some(0);
    row.last_offset = rollout.len() as u64;
    row.output_path = Some(path.display().to_string());
    row.current_msg_id = 0;
    row.anchorless_turn_mode = true;
    row.full_response.clear();
    row.tui_terminal_error = Some(CodexTurnError {
        message: error["message"].as_str().unwrap().into(),
        code: error["codex_error_info"].as_str().unwrap().into(),
    });
    row.input_origin_ids = vec!["quota-restart".into()];
    row.restart_generation = Some(1);
    let row = f.persist(&row);
    let shared = make_shared_data_for_tests();
    assert_eq!(inflight::invalidate_stale_generation(&f.provider, 2), 0);
    assert!(f.durable().unwrap().terminal_receipt.is_none());
    super::restore_inflight_turns(&dead_http(), &shared, &f.provider).await;
    let kept = f
        .durable()
        .expect("unconfirmed notice must survive O ownership");
    assert_eq!(kept.tui_terminal_error, row.tui_terminal_error);
    assert!(kept.terminal_receipt.is_none());
    assert_eq!(kept.recovery_relay_attempts, 1);
    let stale = inflight::TerminalReceiptStamp {
        codex_quota_ack: None,
        outcome: crate::db::turns::TerminalOutcome::Failed,
        confirmed_at: chrono::Utc::now(),
    };
    assert!(matches!(
        inflight::stamp_terminal_receipt_if_matches_identity(
            &f.provider,
            CHANNEL,
            &inflight::InflightTurnIdentity::from_state(&kept),
            kept.turn_nonce.as_deref(),
            stale,
        ),
        inflight::GuardedSaveOutcome::Saved
    ));
    assert!(
        !crate::services::discord::receipt_settle::settle_marked_row(&shared, &f.provider, CHANNEL)
            .await
    );

    let discord = super::o_cut_recorder::start(CHANNEL).await;
    let mailbox = shared.mailbox(ChannelId::new(CHANNEL));
    test_hooks::set_before_cleanup(Box::new(move || {
        Box::pin(async move {
            mailbox
                .restore_active_turn(
                    Arc::new(CancelToken::new()),
                    serenity::UserId::new(7),
                    serenity::MessageId::new(CHANNEL + 1),
                )
                .await;
        })
    }));
    super::restore_inflight_turns(&discord.http, &shared, &f.provider).await;
    let ack = f.durable().expect("actor arrival prevents cleanup");
    assert_eq!(ack.tui_terminal_error, row.tui_terminal_error);
    assert_eq!(
        ack.terminal_receipt.unwrap().outcome,
        crate::db::turns::TerminalOutcome::Failed
    );
    assert_eq!(
        ack.terminal_receipt
            .unwrap()
            .codex_quota_ack
            .unwrap()
            .message_id
            .get(),
        900_001
    );
    assert!(!ack.terminal_delivery_committed);
    assert_eq!(
        discord.calls()[0].reply_to,
        Some(row.user_msg_id.to_string())
    );
    super::restore_inflight_turns(&discord.http, &make_shared_data_for_tests(), &f.provider).await;
    assert!(f.durable().is_none());
    let notices = discord.contents();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("Codex 계정 사용량 한도에 도달"));
    assert!(notices[0].contains("2026-12-13 10:29:00 KST"));
    assert!(!notices[0].contains("응답 내용 없이"));
}
