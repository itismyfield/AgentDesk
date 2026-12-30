use super::*;

pub(super) type StoredDeadLetter = (
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
);

#[derive(Clone)]
struct TooOldLogWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for TooOldLogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("log capture lock")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct DropClock(chrono::DateTime<chrono::Utc>, Instant);

impl super::super::clock::CatchUpClock for DropClock {
    fn sample(&self) -> (chrono::DateTime<chrono::Utc>, Instant) {
        (self.0, self.1)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn production_sweep_replies_only_to_unprocessed_expired_humans_pg() {
    use crate::db::turns::{
        TerminalOutcome, TurnReceipt, discord_delivery_origin, discord_turn_id, record_turn_receipt,
    };
    let root = scoped_runtime_root();
    let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "catch_up_expired_notice",
        "catch-up replies to expired human inputs",
    )
    .await
    else {
        return;
    };
    let pool = pg_db.connect_and_migrate().await;
    let now = message_id_with_age(0, Duration::ZERO);
    let clock = DropClock(now.created_at(), Instant::now());
    let at = |secs: u64| MessageId::new(now.get() - ((secs * 1000) << 22));
    let [
        archived,
        first,
        recorded,
        alias,
        second,
        boundary,
        after_five,
        five,
    ] = [86_408, 86_405, 86_404, 86_403, 86_401, 86_400, 301, 300].map(at);
    let logs = Arc::new(Mutex::new(Vec::new()));
    let writer = TooOldLogWriter(Arc::clone(&logs));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || writer.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _guard = tracing::subscriber::set_default(subscriber);
    for (index, provider) in [ProviderKind::Claude, ProviderKind::Codex]
        .into_iter()
        .enumerate()
    {
        let mut shared = super::super::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        let channel = ChannelId::new(4_453_004 + index as u64);
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = Some(OWNER_ID);
            settings.allowed_user_ids = vec![HUMAN_ID];
            settings.allowed_bot_ids = vec![INFO_BOT_ID];
        }
        record_turn_receipt(
            &pool,
            &TurnReceipt {
                turn_id: &discord_turn_id(channel.get(), recorded.get()),
                channel_id: &channel.to_string(),
                provider: provider.as_str(),
                agent_id: None,
                session_key: None,
                started_at: None,
                confirmed_at: chrono::Utc::now(),
                outcome: TerminalOutcome::Completed,
                consumed_origin_ids: &[discord_delivery_origin(channel.get(), alias.get())],
            },
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO turns_archive(turn_id, channel_id, started_at, finished_at) VALUES ($1, $2, now(), now())")
            .bind(discord_turn_id(channel.get(), archived.get())).bind(channel.to_string()).execute(&pool).await.unwrap();
        let mut messages = vec![
            discord_message(
                channel,
                at(86_402),
                INFO_BOT_ID,
                false,
                "DISPATCH:1f3c2b1a-0000-4000-8000-000000000000 task",
            ),
            discord_message(
                channel,
                at(86_406),
                UNAUTHORIZED_HUMAN_ID,
                false,
                "not authorized",
            ),
        ];
        for id in [archived, first, recorded, alias, boundary, after_five, five] {
            messages.push(discord_message(
                channel,
                id,
                HUMAN_ID,
                false,
                &format!("request {id}"),
            ));
        }
        for expected in [first, second] {
            write_checkpoint(root.path(), &provider, channel, at(86_409).get());
            let api = TestCatchUpApi::new(messages.clone()).with_phase2_messages(Vec::new());
            run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider).with_clock(&clock)).await;
            let state = crate::db::agents::channel_snapshot(&pool, channel.get())
                .await
                .unwrap();
            assert_eq!(state["provider"], provider.as_str());
            assert_eq!(state["floor"], boundary.get() - 1);
            assert_eq!(
                *api.expired.lock().unwrap(),
                [(
                    channel,
                    expected.get(),
                    "하루가 지나 글 1건을 처리하지 못했어요. 필요하면 다시 보내 주세요.".to_owned()
                )]
            );
            assert_eq!(
                queued_sources(&shared, channel).await,
                [boundary, after_five, five]
            );
            assert!(!shared.catch_up_retry_pending.contains_key(&channel));
            messages.retain(|msg| msg.id.get() < boundary.get());
            messages.push(discord_message(
                channel,
                second,
                HUMAN_ID,
                false,
                "new expired request",
            ));
        }
        let dlq = stored_dead_letters(&pool).await;
        for (id, age) in [(first, 86_405), (second, 86_401)] {
            assert!(dlq.iter().any(|row| row.0
                == crate::db::relay_dead_letter::KIND_CATCH_UP_TOO_OLD
                && row.1 == channel.to_string()
                && row.2 == Some(HUMAN_ID.to_string())
                && row.3 == Some(id.to_string())
                && !row.4.is_empty()
                && row.5 == format!("age_secs={age} > max_age_secs=86400")));
        }
        assert!(
            !dlq.iter()
                .any(|row| row.1 == channel.to_string() && row.3 == Some(alias.to_string()))
        );
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM message_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "no unanchored aggregate outbox notice");
    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(logs.lines().any(|line| line.contains("WARN")
        && line.contains("catch-up: dropped too-old message(s)")
        && line.contains("too_old=")));
    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn phase1_exhausted_recovery_hold_ttl_boundary_busy_and_cancel_pg() {
    super::frontier_sweep_tests::exhausted_recovery_tests::assert_hold_ttl_and_cancel_pg(false)
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn phase2_exhausted_recovery_ttl_respects_sender_authorization_pg() {
    super::frontier_sweep_tests::exhausted_recovery_tests::assert_exhausted_recovery_sender_authorization_pg(true).await;
}

#[tokio::test(flavor = "current_thread")]
async fn phase2_exhausted_recovery_expired_hold_does_not_authorize_fresh_dispatch_pg() {
    super::frontier_sweep_tests::exhausted_recovery_tests::assert_exhausted_recovery_fresh_dispatch_ttl_pg(true).await;
}

pub(super) async fn stored_dead_letters(pool: &sqlx::PgPool) -> Vec<StoredDeadLetter> {
    sqlx::query_as(
        "SELECT kind, channel_id, author_id, message_id, content, reason FROM relay_dead_letter ORDER BY id",
    ).fetch_all(pool).await.expect("load dead letters")
}
