use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use adk_discord::services::discord::a2ui::OPENUI;

fn sample() -> Surface {
    Surface::publication(&json!({"version":"1.0","createSurface":{
        "surfaceId":"report","catalogId":OPENUI,"dataModel":{"selected":[]},
        "components":[
            {"id":"root","component":"Card","accent_color":123,"children":["h","f","ctx","inner","table","a","b","s"]},
            {"id":"h","component":"Header","text":"Title","separator":true},
            {"id":"f","component":"Fields","fields":[{"label":"Key","value":"Value"}]},
            {"id":"ctx","component":"Context","text":"details"},
            {"id":"inner","component":"Card","title":"Summary","children":["l"]},
            {"id":"l","component":"List","items":["first",{"text":"second","action":"item"}]},
            {"id":"table","component":"Table","headers":["ID","name"],"rows":[["one","A"]]},
            {"id":"a","component":"Button","child":"la","action":{"event":{"name":"a"}}},
            {"id":"b","component":"Button","child":"lb","action":{"event":{"name":"b"}}},
            {"id":"item","component":"Button","child":"li","oneShot":true,"action":{"event":{"name":"item"}}},
            {"id":"la","component":"Text","text":"A"},{"id":"lb","component":"Text","text":"B"},{"id":"li","component":"Text","text":"Choose"},
            {"id":"s","component":"Select","submitOnSelect":true,"options":[{"label":"Yes","value":"Y"}],"value":{"@path":"/selected"}}
        ]}})).unwrap()
}

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
async fn fixture() -> (TestPostgresDb, PgPool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = discord::HttpBuilder::new("card-fixture")
        .proxy(format!("http://{}", listener.local_addr().unwrap()))
        .ratelimiter_disabled(true)
        .build();
    let app = axum::Router::new().route(
        "/api/v10/channels/42/messages",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            if body["flags"] == 32768 {
                assert_eq!(body["components"][0]["type"], 17);
                axum::Json(json!({"id":"8"}))
            } else {
                let content = body["content"].as_str().unwrap();
                assert!(
                    content.starts_with("-# 📇 카드 텍스트 보기")
                        && content.encode_utf16().count() <= 2000
                );
                axum::Json(json!({"id":"9"}))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let channels = (ChannelId::new(42), ChannelId::new(41));
    let binding = ("relay", "claude");
    let mut envelope = sample().snapshot();
    let receipt = publish(&pool, &http, channels, binding, TOKEN, &envelope)
        .await
        .unwrap();
    assert_eq!(receipt["message_ids"], json!(["8"]));
    envelope["createSurface"]["components"][1]["text"] = json!("한".repeat(4001));
    let receipt = publish(&pool, &http, channels, binding, "fallback", &envelope)
        .await
        .unwrap();
    assert_eq!(receipt["fallback"], true);
    assert!(receipt["message_ids"].as_array().unwrap().len() >= 3);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM discord_chat_cards")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    server.abort();
    (db, pool)
}

fn click(rev: i64, index: usize) -> Click<'static> {
    Click {
        token: TOKEN,
        revision: rev,
        index,
        channel: 42,
        message: 8,
        user: 9,
        values: None,
        provider: "claude",
    }
}

#[tokio::test]
async fn a2ui_openui_card_post_and_single_delivery() {
    let (db, pool) = fixture().await;
    let (body, interactive) = render(&sample(), TOKEN, 0, false).unwrap();
    assert!(interactive);
    assert_eq!(body["flags"], 32768);
    assert_eq!(body["components"][0]["accent_color"], 123);
    let parts = &body["components"][0]["components"];
    assert_eq!(parts[0]["content"], "## Title");
    assert_eq!(parts[3]["content"], "-# details");
    assert_eq!(parts[7]["type"], 9);
    assert_eq!(
        parts[7]["accessory"]["custom_id"],
        format!("a2c:{TOKEN}:0:0")
    );
    let allowed = |_: u64, _: &str| true;
    let c = click(0, 1);
    assert!(!accept(&pool, &c, false, allowed).await.unwrap());
    assert!(!accept(&pool, &c, true, |_, _| false).await.unwrap());
    let (a, b) = tokio::join!(
        accept(&pool, &c, true, allowed),
        accept(&pool, &c, true, allowed)
    );
    assert_ne!(a.unwrap(), b.unwrap());
    let (_, body) = pending(&pool, TOKEN).await.unwrap().unwrap();
    let (x, y) = tokio::join!(
        take_pending(&pool, TOKEN, &body),
        take_pending(&pool, TOKEN, &body)
    );
    assert_ne!(x.unwrap(), y.unwrap());
    sqlx::query("UPDATE discord_chat_cards SET delivery_state='confirmed',displayed_revision=revision,expires_at=now()").execute(&pool).await.unwrap();
    assert!(!accept(&pool, &click(1, 1), true, allowed).await.unwrap());
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn reusable_card_second_action_uses_new_revision() {
    let (db, pool) = fixture().await;
    for idx in [1, 2] {
        let rev = idx as i64 - 1;
        assert!(
            accept(&pool, &click(rev, idx), true, |id, _| id == 41)
                .await
                .unwrap()
        );
        let (_, body) = pending(&pool, TOKEN).await.unwrap().unwrap();
        assert!(take_pending(&pool, TOKEN, &body).await.unwrap());
        assert_eq!(
            body["origin_id"],
            format!("a2ui:{TOKEN}:r{}:{idx}", rev + 1)
        );
        confirm(&pool, TOKEN, &body, &json!({"delivery":"started"}))
            .await
            .unwrap();
        project(&pool, TOKEN, |_, _, body| async move {
            assert!(
                body.to_string()
                    .contains(&format!("a2c:{TOKEN}:{}:2", rev + 1))
            );
            Ok(())
        })
        .await
        .unwrap();
        assert!(
            !accept(&pool, &click(0, 1), true, |_, _| true)
                .await
                .unwrap()
        );
    }
    let values = ["Y".to_owned()];
    let select = Click {
        values: Some(&values),
        ..click(2, 3)
    };
    assert!(accept(&pool, &select, true, |_, _| true).await.unwrap());
    let (_, body) = pending(&pool, TOKEN).await.unwrap().unwrap();
    assert!(take_pending(&pool, TOKEN, &body).await.unwrap());
    assert!(body["text"].as_str().unwrap().contains("select"));
    confirm(&pool, TOKEN, &body, &json!({"delivery":"queued"}))
        .await
        .unwrap();
    project(&pool, TOKEN, |_, _, body| async move {
        assert!(body.to_string().contains(&format!("a2c:{TOKEN}:3:3")));
        assert!(body.to_string().contains("\"default\":true"));
        Ok(())
    })
    .await
    .unwrap();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn card_restart_after_cas_before_http_pg() {
    let (db, pool) = fixture().await;
    assert!(
        accept(&pool, &click(0, 0), true, |_, _| true)
            .await
            .unwrap()
    );
    let before = pending(&pool, TOKEN).await.unwrap().unwrap();
    pool.close().await;
    let pool = db.connect_and_migrate().await;
    assert_eq!(pending(&pool, TOKEN).await.unwrap().unwrap(), before);
    let (_, body) = pending(&pool, TOKEN).await.unwrap().unwrap();
    assert!(take_pending(&pool, TOKEN, &body).await.unwrap());
    assert_eq!(body["channel_id"], "42");
    confirm(&pool, TOKEN, &body, &json!({"delivery":"injected"}))
        .await
        .unwrap();
    project(&pool, TOKEN, |_, _, body| async move {
        assert_eq!(
            body["components"][0]["components"][7]["accessory"]["disabled"],
            true
        );
        Ok(())
    })
    .await
    .unwrap();
    assert!(
        !accept(&pool, &click(1, 1), true, |_, _| true)
            .await
            .unwrap()
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn card_unknown_does_not_mint_new_origin_pg() {
    let (db, pool) = fixture().await;
    assert!(
        accept(&pool, &click(0, 1), true, |_, _| true)
            .await
            .unwrap()
    );
    let (_, body) = pending(&pool, TOKEN).await.unwrap().unwrap();
    assert!(take_pending(&pool, TOKEN, &body).await.unwrap());
    for response in [
        json!({"delivery":"unconfirmed"}),
        json!({"error":"admission_unknown"}),
    ] {
        assert!(!confirm(&pool, TOKEN, &body, &response).await.unwrap());
        assert!(pending(&pool, TOKEN).await.unwrap().is_none());
        assert!(
            !accept(&pool, &click(1, 2), true, |_, _| true)
                .await
                .unwrap()
        );
    }
    pool.close().await;
    db.drop().await;
}
