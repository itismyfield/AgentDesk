//! The real bridge leaves an execution receipt only where it actually ends the execution, carrying
//! the origins its inflight row consumed and no answer text.
use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::services::agent_protocol::StreamMessage;
use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
use crate::services::discord;
use crate::services::discord::formatting::ReplaceLongMessageOutcome;
use crate::services::discord::gateway;
use crate::services::discord::inflight::{self, InflightTurnState};
use crate::services::provider::CancelToken;
use crate::services::turn_orchestrator::Intervention;

const ORIGIN: &str = "G-bridge-origin";
const FOLLOWER_OFFSET: u64 = 1_000;

/// A Discord gateway that delivers directly and always succeeds, so an answer is committed.
struct DirectGateway;

impl gateway::TurnGateway for DirectGateway {
    fn send_message<'a>(
        &'a self,
        _: ChannelId,
        _: &'a str,
    ) -> gateway::GatewayFuture<'a, Result<MessageId, String>> {
        Box::pin(async { Ok(MessageId::new(7_340_999)) })
    }
    fn edit_message<'a>(
        &'a self,
        _: ChannelId,
        _: MessageId,
        _: &'a str,
    ) -> gateway::GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn replace_message_with_outcome<'a>(
        &'a self,
        _: ChannelId,
        _: MessageId,
        _: &'a str,
    ) -> gateway::GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
        Box::pin(async { Ok(ReplaceLongMessageOutcome::EditedOriginal) })
    }
    fn schedule_retry_with_history<'a>(
        &'a self,
        _: ChannelId,
        _: MessageId,
        _: &'a str,
    ) -> gateway::GatewayFuture<'a, ()> {
        Box::pin(async {})
    }
    fn dispatch_queued_turn<'a>(
        &'a self,
        _: ChannelId,
        _: &'a Intervention,
        _: &'a str,
        _: bool,
        _: Option<Arc<crate::services::turn_orchestrator::DispatchLease>>,
    ) -> gateway::GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn validate_live_routing<'a>(
        &'a self,
        _: ChannelId,
    ) -> gateway::GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn requester_mention(&self) -> Option<String> {
        None
    }
    fn can_chain_locally(&self) -> bool {
        false
    }
    fn can_deliver_directly(&self) -> bool {
        true
    }
    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        Some(ProviderKind::Codex)
    }
}

/// What happens to the turn once the bridge saved its entry.
#[derive(Clone, Copy, Debug)]
enum Ending {
    Answer,
    Empty,
    ProviderError,
    UserCancel,
}

struct Ran {
    receipt: Option<(Vec<String>, Option<String>)>,
    row_left: bool,
    running: Option<InputResult>,
    after: Option<InputResult>,
}

async fn run(pool: &sqlx::PgPool, channel: u64, ending: Ending) -> Ran {
    run_with(pool, pool, channel, ending).await
}

/// `run` whose bridge writes through `storage` while the checks read `pool`.
async fn run_with(
    storage: &sqlx::PgPool,
    pool: &sqlx::PgPool,
    channel: u64,
    ending: Ending,
) -> Ran {
    let mut shared = discord::make_shared_data_for_tests_with_storage(Some(storage.clone()));
    let writable = Arc::get_mut(&mut shared).unwrap();
    writable.provider = ProviderKind::Codex;
    writable.restart.current_generation = 17;
    let cancel = Arc::new(CancelToken::new());
    let message = 7_340_000_000 + channel % 1_000;
    let mut row = InflightTurnState::new(
        ProviderKind::Codex,
        channel,
        None,
        1,
        message,
        18,
        "receipt prompt".into(),
        None,
        None,
        None,
        None,
        0,
    );
    row.turn_nonce = cancel.turn_nonce().map(str::to_owned);
    row.headless_process_start = true;
    row.input_origin_ids = vec![ORIGIN.to_string()];
    row.source_message_ids = vec![message, message + FOLLOWER_OFFSET];
    let (channel_id, message_id) = (ChannelId::new(channel), MessageId::new(message));
    let start = discord::mailbox_try_start_turn(
        &shared,
        channel_id,
        cancel.clone(),
        UserId::new(1),
        message_id,
    );
    assert!(start.await);
    discord::increment_global_active(&shared, "test_bridge_admission");
    inflight::save_inflight_state(&row).unwrap();
    let entry = inflight::load_inflight_state(&ProviderKind::Codex, channel).unwrap();

    let mut bridge = super::super::bridge_entry_persist::entry_abort_mailbox_tests::seed_context(
        "",
        row.clone(),
    );
    bridge.gateway = Arc::new(DirectGateway);
    bridge.user_msg_id = Some(message_id);
    bridge.user_text_owned = "receipt prompt".into();
    bridge.role_binding = Some(crate::services::discord::settings::RoleBinding {
        role_id: "receipt-agent".into(),
        prompt_file: String::new(),
        provider: Some(ProviderKind::Codex),
        model: None,
        reasoning_effort: None,
        peer_agents_enabled: false,
        memory: Default::default(),
    });
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
    bridge.completion_tx = Some(completion_tx);
    let (tx, rx) = std::sync::mpsc::channel();
    super::super::bridge_entry_persist::spawn_turn_bridge(
        shared.clone(),
        cancel.clone(),
        rx,
        bridge,
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !inflight::load_inflight_state(&ProviderKind::Codex, channel)
        .is_some_and(|saved| saved.save_generation > entry.save_generation)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "bridge never saved its entry"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let channels = [OriginChannel {
        provider: "codex".into(),
        channel_id: channel,
    }];
    let running = lookup(pool, "receipt-agent", ORIGIN, &channels)
        .await
        .unwrap();

    let frames = match ending {
        Ending::Answer => vec![
            StreamMessage::Text {
                content: "final answer".into(),
            },
            StreamMessage::Done {
                result: "final answer".into(),
                session_id: None,
            },
        ],
        Ending::Empty => vec![StreamMessage::Done {
            result: String::new(),
            session_id: None,
        }],
        Ending::ProviderError => vec![StreamMessage::Error {
            message: "provider exited".into(),
            stdout: String::new(),
            stderr: String::new(),
            exit_code: Some(1),
        }],
        Ending::UserCancel => Vec::new(),
    };
    if matches!(ending, Ending::UserCancel) {
        cancel
            .cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    for frame in frames {
        tx.send(frame).unwrap();
    }
    drop(tx);
    tokio::time::timeout(Duration::from_secs(20), completion_rx)
        .await
        .expect("the bridge reports")
        .unwrap();
    let receipt: Option<(Vec<String>, Option<String>)> = sqlx::query_as(
        "SELECT consumed_origin_ids, terminal_outcome FROM turns
         WHERE turn_id = $1 AND terminal_outcome IS NOT NULL",
    )
    .bind(format!("discord:{channel}:{message}"))
    .fetch_optional(pool)
    .await
    .unwrap();
    let row_left = inflight::load_inflight_state(&ProviderKind::Codex, channel).is_some();
    let after = lookup(pool, "receipt-agent", ORIGIN, &channels)
        .await
        .unwrap();
    shared.mailboxes.remove_fixture_for_test(channel_id);
    Ran {
        receipt,
        row_left,
        running,
        after,
    }
}

/// Each real ending of a managed execution commits one receipt naming the consumed origin,
/// and only an answer proves delivery for the merged inputs.
#[tokio::test(flavor = "current_thread")]
async fn each_real_ending_commits_its_receipt_before_the_row_goes_pg() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents (id, name) VALUES ('receipt-agent', 'Receipt Agent')")
        .execute(&pool)
        .await
        .unwrap();
    for (n, (ending, outcome)) in [
        (Ending::Answer, "completed"),
        (Ending::Empty, "empty"),
        (Ending::ProviderError, "failed"),
        (Ending::UserCancel, "cancelled"),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 7_340_510 + n as u64;
        let ran = run(&pool, channel, ending).await;
        let message = 7_340_000_000 + channel % 1_000;
        let execution = format!("discord:{channel}:{message}");
        let mut origins = vec![ORIGIN.to_string()];
        if matches!(ending, Ending::Answer) {
            origins.extend(
                [message, message + FOLLOWER_OFFSET]
                    .map(|id| crate::db::turns::discord_delivery_origin(channel, id)),
            );
        }
        origins.sort_unstable();
        assert_eq!(
            ran.running,
            Some(InputResult::Running {
                channel_id: channel,
                execution_id: execution.clone(),
            }),
            "{ending:?}: the running row names the origin"
        );
        let mut receipt = ran.receipt;
        if let Some((actual_origins, _)) = &mut receipt {
            actual_origins.sort_unstable();
        }
        assert_eq!(
            receipt,
            Some((origins, Some(outcome.to_string()))),
            "{ending:?}"
        );
        assert!(!ran.row_left, "{ending:?}: the execution's row was cleared");
        let Some(InputResult::Terminal(found)) = ran.after else {
            panic!("{ending:?}: the origin reads its receipt: {:?}", ran.after);
        };
        assert_eq!(
            (found.turn_id.as_str(), found.terminal_outcome.as_str()),
            (execution.as_str(), outcome),
            "{ending:?}"
        );
        let answer = crate::services::agents::input_result::final_answer(
            &pool,
            "receipt-agent",
            ORIGIN,
            &found,
        )
        .await
        .unwrap();
        assert_eq!(
            answer.as_ref().map(|answer| answer.text.as_str()),
            matches!(ending, Ending::Answer).then_some("final answer"),
            "{ending:?}"
        );
    }
    pool.close().await;
    db.drop().await;
}

/// A pool whose every acquire fails at once, as when the database is unreachable.
fn blocked_pool() -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(50))
        .connect_lazy("postgres://agentdesk@127.0.0.1:1/blocked")
        .unwrap()
}

/// While the receipt cannot commit the bridge keeps the ended row marked, which already reads
/// terminal; the next admission records exactly that receipt and removes the row.
#[tokio::test(flavor = "current_thread")]
async fn a_blocked_commit_keeps_the_row_marked_until_admission_records_it_pg() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_340_530;
    let message = 7_340_000_000 + channel % 1_000;
    let execution = format!("discord:{channel}:{message}");

    let ran = run_with(&blocked_pool(), &pool, channel, Ending::Answer).await;
    assert_eq!(ran.receipt, None, "nothing reached the database");
    assert!(ran.row_left, "the row stays while its receipt is owed");
    let row = inflight::load_inflight_state(&ProviderKind::Codex, channel).unwrap();
    let mark = row.terminal_receipt.expect("the kept row carries the mark");
    assert_eq!(mark.outcome, crate::db::turns::TerminalOutcome::Completed);
    let Some(InputResult::Terminal(found)) = ran.after else {
        panic!("the marked row reads terminal: {:?}", ran.after);
    };
    assert_eq!(
        (found.turn_id.as_str(), found.terminal_outcome.as_str()),
        (execution.as_str(), "completed")
    );

    let healthy = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let settled = crate::services::discord::receipt_settle::settle_marked_row(
        &healthy,
        &ProviderKind::Codex,
        channel,
    )
    .await;
    assert!(settled, "admission records the mark");
    assert!(inflight::load_inflight_state(&ProviderKind::Codex, channel).is_none());
    let mut recorded: (Vec<String>, String, chrono::DateTime<chrono::Utc>) = sqlx::query_as(
        "SELECT consumed_origin_ids, terminal_outcome, terminal_confirmed_at FROM turns
         WHERE turn_id = $1",
    )
    .bind(&execution)
    .fetch_one(&pool)
    .await
    .unwrap();
    recorded.0.sort_unstable();
    let mut expected_origins = vec![
        ORIGIN.to_string(),
        crate::db::turns::discord_delivery_origin(channel, message),
        crate::db::turns::discord_delivery_origin(channel, message + FOLLOWER_OFFSET),
    ];
    expected_origins.sort_unstable();
    assert_eq!(recorded.0, expected_origins);
    assert_eq!(recorded.1, "completed");
    assert_eq!(
        recorded.2.timestamp_micros(),
        mark.confirmed_at.timestamp_micros()
    );
    pool.close().await;
    db.drop().await;
}
