//! A batch held because some of its sources were already submitted asks only for its new part; a
//! proven-unsent original still asks for a plain resend.
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::queue_io::input_owner::notice::drain;
use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use poise::serenity_prelude::ChannelId;
use serde_json::json;

const CHANNEL: u64 = 7_272_611;
const BASE: u64 = 1_490_000_000_000_008_000;
const OPAQUE: &str = "필요한 새 부분을 따로 보내 주세요";
const RESEND: &str = "필요하면 같은 내용을 다시 보내 주세요";

fn item(n: u64, sources: &[u64], reply: Option<&str>) -> PendingQueueItem {
    let ids: Vec<u64> = sources.iter().map(|s| BASE + s).collect();
    serde_json::from_value(json!({"author_id":7,"message_id":BASE + n,"channel_id":CHANNEL,
        "source_message_ids":ids,"queued_generation":5,"text":format!("input {n}"),"reply_context":reply}))
    .unwrap()
}

async fn posts(pool: &sqlx::PgPool, channel: u64) -> Vec<String> {
    sqlx::query_scalar("SELECT content FROM message_outbox WHERE target = $1 ORDER BY id")
        .bind(format!("channel:{channel}"))
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn a_batch_over_a_submitted_source_asks_only_for_its_new_part_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(CHANNEL));
    handle
        .v2_adopt(
            root.join("claude")
                .join("opaque")
                .join(format!("{CHANNEL}.json")),
            "opaque".into(),
        )
        .await
        .unwrap();
    handle
        .v2_admit_ticket(item(1, &[1], None), "opaque-1".into())
        .await
        .unwrap();
    let attempt = json!({"nonce":"q1","provider":"claude",
        "target":{"host":"tmux","owner":"opaque-q1","root":"/test","execution_nonce":"e"},
        "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}});
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
            let key =
                owner.reserve_unit(attempt, |item| Some((String::new(), item.text.clone())))?;
            drop(owner.arm(&key, 1)?);
            owner.settle(&key, true, 2)
        })
        .await
        .unwrap();
    handle
        .v2_admit_ticket(item(2, &[1, 2], Some("quoted")), "opaque-2".into())
        .await
        .unwrap();
    let retained = handle
        .v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.json()?["retained_inputs"].clone()))
        .await
        .unwrap();
    assert_eq!(retained[0]["disposition"], "opaque_unsent", "{retained}");

    let id = BASE + 2;
    let mock = MockDiscord::start_with(std::sync::Arc::new(move |_, path| {
        let resource = format!("/api/v10/channels/{CHANNEL}");
        let message = path.strip_prefix(&format!("{resource}/messages/")).and_then(|v| v.parse::<u64>().ok());
        if let Some(message) = message {
            let content = if message == id {
                format!("첫  줄\n🙂 @everyone <@123> {}감춰진끝", "한".repeat(80))
            } else {
                "둘째  요청\nAuthorization: Bearer confidential\n||숨긴 글||".into()
            };
            Some((200, message_json(message, CHANNEL, 7, &content, "2026-11-01T00:00:00Z")))
        } else if path == resource {
            let thread = json!({"id": CHANNEL, "type": 11, "parent_id": "111", "guild_id": "42", "name": "thread"});
            Some((200, thread))
        } else {
            None
        }
    })).await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let _rest = crate::services::discord::shared_state::test_rest::install(mock.http.clone());
    let http = || shared.serenity_http_or_token_fallback();
    assert_eq!(
        drain(&pool, &handle, "claude", CHANNEL, Some(&http))
            .await
            .unwrap(),
        1
    );
    let posted = posts(&pool, CHANNEL).await;
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(posted[0].contains(OPAQUE), "{posted:?}");
    assert!(!posted[0].contains(RESEND), "{posted:?}");
    assert!(posted[0].contains(&format!(
        "원문: 첫 줄 🙂 ＠everyone ‹＠123› {}...",
        "한".repeat(72 - "첫 줄 🙂 @everyone <@123> ".chars().count())
    )));
    assert!(posted[0].contains(&format!(
        "...\n원본 메시지: <https://discord.com/channels/42/{CHANNEL}/{id}>"
    )));
    assert!(!posted[0].contains("감춰진끝") && !posted[0].contains("quoted"));

    // The same owed entry proven unsent keeps the resend wording.
    let mut known = retained[0].clone();
    known["disposition"] = json!("known_not_sent");
    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    super::enqueue(
        &pool,
        "claude",
        CHANNEL + 1,
        "opaque",
        &known,
        Some((&mock.http, until)),
    )
    .await
    .unwrap();
    let posted = posts(&pool, CHANNEL + 1).await;
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(posted[0].contains(RESEND), "{posted:?}");
    assert!(!posted[0].contains(OPAQUE), "{posted:?}");
    assert!(!posted[0].contains("원문:") && !posted[0].contains("원본 메시지:"));
    handle
        .v2_admit_ticket(item(3, &[3], None), "opaque-3".into())
        .await
        .unwrap();
    handle
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            owner.hold_readiness(&owner.front().ok_or("no front")?, "missing_launch", 1_000)?;
            owner.tick(11_000)?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        drain(&pool, &handle, "claude", CHANNEL, Some(&http))
            .await
            .unwrap(),
        1
    );
    let posted = posts(&pool, CHANNEL).await;
    assert!(posted[1].contains("원문은 보관하지 않으며") && posted[1].contains("원문: 둘째 요청"));
    assert!(!posted[1].contains("confidential") && !posted[1].contains("숨긴 글"));
    assert!(posted[1].contains(&format!(
        "https://discord.com/channels/42/{CHANNEL}/{}",
        id + 1
    )));
}
#[tokio::test(flavor = "current_thread")]
async fn input_hold_notice_is_one_row_per_hold_with_resend_guidance_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let post = |hold| super::input_hold(&pool, "claude", CHANNEL, ("execution", hold));
    let first = post("hold-1").await.unwrap();
    assert_eq!(post("hold-1").await.unwrap(), first);
    let second = post("hold-2").await.unwrap();
    assert_ne!(second, first);
    let rows = sqlx::query_as::<_, (i64, String, String, String, bool)>(
        "SELECT id, reason_code, session_key, content,
                dedupe_key IS NOT NULL AND dedupe_expires_at IS NULL AS persistent
         FROM message_outbox WHERE target = $1 ORDER BY id",
    )
    .bind(format!("channel:{CHANNEL}"))
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    let expected = [(first, "hold-1"), (second, "hold-2")];
    for ((id, reason, key, text, persistent), (expected_id, hold)) in rows.into_iter().zip(expected)
    {
        assert_eq!(id, expected_id);
        assert!(persistent);
        assert_eq!(reason, "input.hold");
        assert_eq!(key, format!("input-hold:execution:{hold}"));
        assert!(text.contains("미전달로 처리했습니다") && text.contains("새 메시지로 보내 주세요"));
        assert!(super::is_non_turn(&text));
    }
    drop(pool);
    db.drop().await;
}
