use super::*;
use axum::{
    Json, Router,
    http::{Method, StatusCode},
    response::IntoResponse,
};
use std::sync::atomic::{AtomicUsize, Ordering};

pub async fn discord(
    content: &str,
    with_button: bool,
) -> (
    Arc<serenity::Http>,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let deletes = Arc::new(AtomicUsize::new(0));
    let observed = deletes.clone();
    let content = content.to_owned();
    let app = Router::new().fallback(move |method: Method| {
        let observed = observed.clone();
        let content = content.clone();
        async move {
            if method == Method::DELETE {
                observed.fetch_add(1, Ordering::SeqCst);
                return StatusCode::NO_CONTENT.into_response();
            }
            assert_eq!(method, Method::GET, "cleanup must never create or edit a message");
            let components = if with_button {
                serde_json::json!([{"type":1,"components":[{"type":2,"style":2,"label":"새 세션 시작","custom_id":"idle_recap:clear:4242"}]}])
            } else { serde_json::json!([]) };
            Json(serde_json::json!({
                "id":"4242", "channel_id":"777", "content":content,
                "author":{"id":"1","username":"test","discriminator":"0001","avatar":null},
                "timestamp":"2026-09-27T00:00:00+00:00", "edited_timestamp":null,
                "tts":false, "mention_everyone":false, "mentions":[], "mention_roles":[],
                "attachments":[], "embeds":[], "pinned":false, "type":0,
                "components":components
            })).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (http, deletes, server)
}

pub async fn seed_for_channel(pool: &PgPool, message: i64, channel: u64) {
    sqlx::query("INSERT INTO sessions (session_key, provider, idle_recap_message_id, idle_recap_channel_id) VALUES ('recap-cleanup', 'claude', $1, $2)")
        .bind(message).bind(channel as i64).execute(pool).await.unwrap();
}

pub async fn assert_cleared(pool: &PgPool, deletes: &AtomicUsize, boundary: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while pointer(pool).await.is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{boundary} must clear the recorded idle-card pointer"));
    assert_eq!(
        deletes.load(Ordering::SeqCst),
        1,
        "{boundary} must delete the captured idle card exactly once"
    );
}

pub async fn pointer(pool: &PgPool) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT idle_recap_message_id FROM sessions WHERE session_key = 'recap-cleanup'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}
