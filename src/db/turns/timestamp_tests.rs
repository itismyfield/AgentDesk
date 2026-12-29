use super::*;
use chrono::{DateTime, Duration, Local, SubsecRound, Utc};

#[tokio::test]
async fn utc_session_preserves_turn_instants_pg() {
    if std::env::var_os("AGENTDESK_TURNS_TIMESTAMP_CHILD").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "db::turns::timestamp_tests::utc_session_preserves_turn_instants_pg",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("TZ", "Asia/Seoul")
            .env("AGENTDESK_TURNS_TIMESTAMP_CHILD", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed; 0 failed"),
            "timestamp subprocess failed: {stdout}\n{stderr}"
        );
        print!("{stdout}");
        return;
    }
    assert_eq!(Local::now().offset().local_minus_utc(), 9 * 60 * 60);
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "turn_timestamps",
        "turn timestamp storage",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    sqlx::query("SET TIME ZONE 'UTC'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SHOW TIME ZONE")
            .fetch_one(&pool)
            .await
            .unwrap(),
        "UTC"
    );
    let confirmed_at = Utc::now().trunc_subsecs(6);
    for (label, started, finished, expected) in [
        ("missing", None, None, None),
        ("blank", Some(" \t"), Some(""), None),
        (
            "legacy local midnight",
            Some(" 2026-10-28 00:00:00.123456 "),
            Some("2026-10-28 00:00:00.123456"),
            Some("2026-10-27T15:00:00.123456Z"),
        ),
        (
            "explicit offsets",
            Some("2026-10-28T00:00:00.123456+09:00"),
            Some("2026-10-27T11:00:00.123456-04:00"),
            Some("2026-10-27T15:00:00.123456Z"),
        ),
        (
            "UTC and postgres text",
            Some("2026-10-27T15:00:00Z"),
            Some("2026-10-27 15:00:00+00"),
            Some("2026-10-27T15:00:00Z"),
        ),
    ] {
        let receipt = TurnReceipt {
            turn_id: label,
            channel_id: "timestamp-channel",
            agent_id: None,
            provider: "claude",
            session_key: None,
            started_at: started,
            consumed_origin_ids: &[],
            outcome: TerminalOutcome::Completed,
            confirmed_at,
        };
        let mut entry = PersistTurnOwned {
            turn_id: label.into(),
            session_key: None,
            thread_id: None,
            thread_title: None,
            channel_id: receipt.channel_id.into(),
            agent_id: None,
            provider: Some(receipt.provider.into()),
            session_id: Some("native".into()),
            started_at: started.map(str::to_owned),
            finished_at: finished.map(str::to_owned),
            token_usage: TurnTokenUsage::default(),
        };
        let native = record_native_turn_receipt(&pool, &receipt, None, None).await;
        let stored = || {
            sqlx::query_as::<_, (DateTime<Utc>, DateTime<Utc>, Option<String>)>(
                "SELECT started_at, finished_at, session_id FROM turns WHERE turn_id = $1",
            )
            .bind(label)
            .fetch_one(&pool)
        };
        if let Some(expected) = expected {
            native.unwrap();
            let instant = DateTime::parse_from_rfc3339(expected)
                .unwrap()
                .with_timezone(&Utc);
            let original = (instant, confirmed_at, None);
            assert_eq!(stored().await.unwrap(), original, "{label}");
            for (bad_start, bad_finish) in [
                ("not-a-timestamp", finished.unwrap()),
                (started.unwrap(), "2026-02-30 12:00:00"),
            ] {
                entry.started_at = Some(bad_start.into());
                entry.finished_at = Some(bad_finish.into());
                assert!(
                    complete_native_metadata(&pool, &entry, receipt.outcome)
                        .await
                        .is_err()
                );
                assert_eq!(stored().await.unwrap(), original, "{label}");
            }
            entry.started_at = started.map(str::to_owned);
            entry.finished_at = finished.map(str::to_owned);
            assert!(
                complete_native_metadata(&pool, &entry, receipt.outcome)
                    .await
                    .unwrap()
                    .is_some()
            );
            assert_eq!(
                stored().await.unwrap(),
                (instant, instant, Some("native".into())),
                "{label}"
            );
        } else {
            assert!(native.is_err(), "{label}");
            let before = Utc::now() - Duration::seconds(1);
            record_turn_receipt(&pool, &receipt).await.unwrap();
            let after = Utc::now();
            let created: DateTime<Utc> =
                sqlx::query_scalar("SELECT created_at FROM turns WHERE turn_id = $1")
                    .bind(label)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert!((before..=after).contains(&created));
            assert!(
                complete_native_metadata(&pool, &entry, receipt.outcome)
                    .await
                    .is_err()
            );
            assert_eq!(
                stored().await.unwrap(),
                (confirmed_at, confirmed_at, None),
                "{label}"
            );
        }
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM turns")
            .fetch_one(&pool)
            .await
            .unwrap(),
        5
    );
    pool.close().await;
    db.drop().await;
}
