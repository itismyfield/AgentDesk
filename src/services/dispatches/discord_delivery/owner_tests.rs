use crate::services::discord::health::slot_row_host_refusal;
use crate::services::dispatches::discord_delivery::HttpDispatchTransport;

/// The dispatch thread owner is `discord.owner_id`; a legacy `escalation`
/// owner in the same YAML no longer redirects it.
#[test]
fn dispatch_thread_owner_comes_from_discord_owner_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agentdesk.yaml");
    std::fs::write(
        &path,
        "server:\n  port: 8791\ndiscord:\n  owner_id: 111\nescalation:\n  owner_user_id: 999\n",
    )
    .unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_CONFIG", &path);
    let transport = HttpDispatchTransport::from_runtime_with_pg(None, slot_row_host_refusal);
    assert_eq!(transport.thread_owner_user_id, Some(111));

    std::fs::write(&path, "server:\n  port: 8791\n").unwrap();
    let transport = HttpDispatchTransport::from_runtime_with_pg(None, slot_row_host_refusal);
    assert_eq!(transport.thread_owner_user_id, None);
}

mod transport_tests {
    use crate::services::dispatches::discord_delivery::transport::*;
    use crate::services::dispatches::discord_delivery::transport::{
        DISCORD_RATE_LIMIT_MAX_BACKOFF, parse_retry_after,
    };
    use axum::{Router, extract::State, http::StatusCode, response::IntoResponse, routing::post};
    use std::sync::{Arc, Mutex};

    type MentionPayloads = Arc<Mutex<Vec<serde_json::Value>>>;

    #[derive(Clone)]
    struct MentionWire {
        payloads: MentionPayloads,
        replies: Arc<Vec<StatusCode>>,
    }

    async fn capture_mention_request(
        State(state): State<MentionWire>,
        axum::Json(payload): axum::Json<serde_json::Value>,
    ) -> axum::response::Response {
        let status = {
            let mut payloads = state.payloads.lock().unwrap();
            let index = payloads.len();
            payloads.push(payload);
            state
                .replies
                .get(index)
                .copied()
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        };
        match status {
            StatusCode::TOO_MANY_REQUESTS => (
                status,
                [(axum::http::header::RETRY_AFTER, "0")],
                axum::Json(serde_json::json!({"retry_after": 0, "message": "rate limited"})),
            )
                .into_response(),
            StatusCode::BAD_REQUEST => (
                status,
                axum::Json(serde_json::json!({
                    "code": 50035,
                    "message": "BASE_TYPE_MAX_LENGTH: Must be 2000 or fewer in length."
                })),
            )
                .into_response(),
            _ => (
                status,
                axum::Json(serde_json::json!({"id": "p2-wire-message"})),
            )
                .into_response(),
        }
    }

    async fn mention_proxy(
        replies: Vec<StatusCode>,
    ) -> (MentionPayloads, String, tokio::task::JoinHandle<()>) {
        let payloads = MentionPayloads::default();
        let app = Router::new()
            .route("/channels/123/messages", post(capture_mention_request))
            .with_state(MentionWire {
                payloads: payloads.clone(),
                replies: Arc::new(replies),
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (payloads, base, server)
    }

    fn assert_user_mentions_only(payload: &serde_json::Value) {
        assert_eq!(
            payload["allowed_mentions"]["parse"],
            serde_json::json!(["users"])
        );
        assert!(payload["content"].as_str().unwrap().contains("<@1234>"));
    }

    #[tokio::test]
    async fn p2_allowed_mentions_raw_post_without_override_wire_keeps_users() {
        let (payloads, base, server) = mention_proxy(vec![StatusCode::OK]).await;
        let content = "<@1234> @everyone @here <@&5678> 직접 알림";
        let id =
            post_raw_message_once(&reqwest::Client::new(), "test-token", &base, "123", content)
                .await
                .unwrap();
        server.abort();
        assert_eq!(id, "p2-wire-message");
        let payloads = payloads.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0]["content"], content);
        assert_user_mentions_only(&payloads[0]);
    }

    #[tokio::test]
    async fn p2_allowed_mentions_dispatch_fallback_and_rate_limit_retries_wire() {
        crate::services::discord::outbound::install_engine_ports();
        let (payloads, base, server) = mention_proxy(vec![
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::BAD_REQUEST,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::OK,
        ])
        .await;
        let mentions = "<@1234> @everyone @here <@&5678>";
        let primary = format!("{mentions} {}", "A".repeat(180));
        let minimal = format!("minimal {mentions}");
        let outcome = post_dispatch_message_to_channel_with_delivery(
            &reqwest::Client::new(),
            "test-token",
            &base,
            "123",
            &primary,
            &minimal,
            None,
        )
        .await
        .unwrap();
        server.abort();
        assert_eq!(outcome.message_id, "p2-wire-message");
        assert_eq!(outcome.delivery.status, "fallback");
        assert_eq!(
            outcome.delivery.fallback_kind.as_deref(),
            Some("MinimalFallback")
        );
        let payloads = payloads.lock().unwrap();
        assert_eq!(payloads.len(), 4);
        for (payload, content) in payloads
            .iter()
            .zip([&primary, &primary, &minimal, &minimal])
        {
            assert_eq!(payload["content"], *content);
            assert_user_mentions_only(payload);
        }
    }

    #[test]
    fn parse_retry_after_reads_seconds_and_rejects_garbage() {
        use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};

        // #2842: Discord sends Retry-After as (possibly fractional) seconds.
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("1.5"));
        assert_eq!(
            parse_retry_after(&headers),
            Some(std::time::Duration::from_secs_f64(1.5))
        );

        headers.insert(RETRY_AFTER, HeaderValue::from_static("0"));
        assert_eq!(parse_retry_after(&headers), Some(std::time::Duration::ZERO));

        // Unparseable / absent header => no backoff hint (caller uses default).
        headers.insert(RETRY_AFTER, HeaderValue::from_static("soon"));
        assert_eq!(parse_retry_after(&headers), None);
        assert_eq!(parse_retry_after(&HeaderMap::new()), None);

        // A huge/hostile finite value must NOT panic in Duration::from_secs_f64;
        // it is clamped to the max backoff ceiling instead.
        headers.insert(RETRY_AFTER, HeaderValue::from_static("1e30"));
        assert_eq!(
            parse_retry_after(&headers),
            Some(DISCORD_RATE_LIMIT_MAX_BACKOFF)
        );
    }
}

mod issue_announcements_tests {
    use crate::services::issue_announcements::{
        render_active_card, send_issue_announcement_message,
    };
    use chrono::Utc;

    #[tokio::test(flavor = "current_thread")]
    async fn p2_allowed_mentions_issue_title_announcement_wire_preserves_content_on_retry() {
        use axum::{
            Json, Router,
            extract::State,
            http::{StatusCode, header::RETRY_AFTER},
            response::{IntoResponse, Response},
            routing::{patch, post},
        };
        use serde_json::{Value, json};
        use std::sync::{Arc, Mutex};

        async fn receive(
            State(payloads): State<Arc<Mutex<Vec<Value>>>>,
            Json(payload): Json<Value>,
        ) -> Response {
            let attempt = {
                let mut payloads = payloads.lock().unwrap();
                payloads.push(payload);
                payloads.len()
            };
            if attempt == 1 {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(RETRY_AFTER, "0")],
                    Json(json!({"retry_after": 0, "message": "rate limited"})),
                )
                    .into_response()
            } else {
                Json(json!({"id": "9001"})).into_response()
            }
        }

        crate::services::discord::outbound::install_engine_ports();
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let payloads = Arc::new(Mutex::new(Vec::<Value>::new()));
        let app = Router::new()
            .route("/channels/123/messages", post(receive))
            .route(
                "/channels/123/messages/9001",
                patch(|| async {
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"code": 10008, "message": "Unknown Message"})),
                    )
                }),
            )
            .with_state(payloads.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let _env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_DISCORD_API_BASE_URL",
            std::ffi::OsStr::new(&base),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let title = "<@1234> @everyone @here <@&5678> 이슈 제목";
        let content = render_active_card(7419, title, Some("project-agentdesk"), Utc::now());
        let correlation = format!("p2-issue-wire:{}", uuid::Uuid::new_v4());
        let id = send_issue_announcement_message(
            "test-token",
            "123",
            None,
            &content,
            &correlation,
            "created",
        )
        .await
        .unwrap();
        let duplicate_id = send_issue_announcement_message(
            "test-token",
            "123",
            None,
            &content,
            &correlation,
            "created",
        )
        .await
        .unwrap();
        let edit_error = send_issue_announcement_message(
            "test-token",
            "123",
            Some(&id),
            &content,
            &correlation,
            "completed",
        )
        .await
        .unwrap_err();
        server.abort();
        assert_eq!(id, "9001");
        assert_eq!(duplicate_id, id);
        assert_eq!(edit_error.http_status, Some(StatusCode::NOT_FOUND));
        assert_eq!(edit_error.discord_error_code, Some(10008));
        assert_eq!(
            edit_error.to_string(),
            r#"Discord edit failed for message 9001: 404 Not Found {"code":10008,"message":"Unknown Message"}"#
        );
        let payloads = payloads.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        for payload in payloads.iter() {
            assert_eq!(payload["content"], content);
            assert!(payload["content"].as_str().unwrap().contains(title));
            assert_eq!(payload["allowed_mentions"]["parse"], json!(["users"]));
        }
    }
}
