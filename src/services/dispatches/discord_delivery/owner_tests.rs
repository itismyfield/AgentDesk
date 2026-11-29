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
    use axum::{
        Json, Router,
        extract::State,
        http::StatusCode,
        response::IntoResponse,
        routing::{get, post},
    };
    use serde_json::json;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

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
    fn discord_api_url_normalizes_boundaries() {
        assert_eq!(
            discord_api_url("https://discord.test/", "/channels/123/messages"),
            "https://discord.test/channels/123/messages"
        );
    }

    #[test]
    fn detects_discord_length_error_shapes() {
        assert!(is_discord_length_error(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"code":50035,"message":"BASE_TYPE_MAX_LENGTH"}"#,
        ));
        assert!(!is_discord_length_error(
            reqwest::StatusCode::FORBIDDEN,
            "BASE_TYPE_MAX_LENGTH",
        ));
    }

    #[test]
    fn discord_error_code_from_body_reads_typed_json_code() {
        assert_eq!(
            discord_error_code_from_body(r#"{"message":"Missing Access","code":50001}"#),
            Some(50001)
        );
        assert_eq!(discord_error_code_from_body("Missing Access 50001"), None);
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

    #[test]
    fn thread_creation_fallback_preserves_existing_delivery_detail() {
        let result = DispatchNotifyDeliveryResult::success(
            "dispatch-1517",
            "notify",
            "delivered with minimal fallback",
        )
        .with_thread_creation_fallback("thread creation failed with 403");

        assert_eq!(result.status, "fallback");
        assert_eq!(
            result.fallback_kind.as_deref(),
            Some("ThreadCreationParentChannel")
        );
        assert_eq!(
            result.detail.as_deref(),
            Some("thread creation failed with 403; delivered with minimal fallback")
        );
    }

    fn roundtrip_delivery(delivery: DispatchNotifyDeliveryResult) -> DispatchNotifyDeliveryResult {
        let value = serde_json::to_value(&delivery).expect("delivery DTO serializes");
        serde_json::from_value(value).expect("delivery DTO deserializes")
    }

    #[test]
    fn delivery_result_dto_pins_success_path() {
        let delivery = roundtrip_delivery(DispatchNotifyDeliveryResult::success(
            "dispatch-ok",
            "notify",
            "sent",
        ));

        assert_eq!(delivery.status, "success");
        assert_eq!(delivery.dispatch_id, "dispatch-ok");
        assert_eq!(delivery.action, "notify");
        assert_eq!(delivery.detail.as_deref(), Some("sent"));
        assert_eq!(delivery.fallback_kind, None);
    }

    #[test]
    fn delivery_result_dto_pins_duplicate_path() {
        let delivery = roundtrip_delivery(DispatchNotifyDeliveryResult::duplicate(
            "dispatch-dup",
            "already sent",
        ));

        assert_eq!(delivery.status, "duplicate");
        assert_eq!(delivery.dispatch_id, "dispatch-dup");
        assert_eq!(
            delivery.correlation_id.as_deref(),
            Some("dispatch:dispatch-dup")
        );
        assert_eq!(
            delivery.semantic_event_id.as_deref(),
            Some("dispatch:dispatch-dup:notify")
        );
    }

    #[test]
    fn delivery_result_dto_pins_permanent_failure_path() {
        let delivery = roundtrip_delivery(DispatchNotifyDeliveryResult::permanent_failure(
            "dispatch-fail",
            "notify",
            "discord rejected",
        ));

        assert_eq!(delivery.status, "permanent_failure");
        assert_eq!(delivery.dispatch_id, "dispatch-fail");
        assert_eq!(delivery.action, "notify");
        assert_eq!(delivery.detail.as_deref(), Some("discord rejected"));
    }

    #[tokio::test]
    async fn post_dispatch_message_retries_with_minimal_fallback_after_length_error() {
        crate::services::discord::outbound::install_engine_ports();
        #[derive(Default)]
        struct MockState {
            calls: usize,
            posted_messages: Vec<String>,
        }

        async fn post_message(
            State(state): State<Arc<Mutex<MockState>>>,
            body: String,
        ) -> impl IntoResponse {
            let content = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|value| {
                    value
                        .get("content")
                        .and_then(|content| content.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_default();
            let mut guard = state.lock().unwrap();
            guard.calls += 1;
            guard.posted_messages.push(content);
            if guard.calls == 1 {
                return (
                    StatusCode::BAD_REQUEST,
                    axum::Json(serde_json::json!({
                        "code": 50035,
                        "errors": {
                            "content": {
                                "_errors": [{
                                    "code": "BASE_TYPE_MAX_LENGTH",
                                    "message": "Must be 2000 or fewer in length."
                                }]
                            }
                        }
                    })),
                )
                    .into_response();
            }

            (
                StatusCode::OK,
                axum::Json(serde_json::json!({ "id": "message-minimal" })),
            )
                .into_response()
        }

        let state = Arc::new(Mutex::new(MockState::default()));
        let app = Router::new()
            .route("/channels/{channel_id}/messages", post(post_message))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let primary_message = "A".repeat(180);
        let minimal_message = "minimal fallback message";
        let outcome = post_dispatch_message_to_channel_with_delivery(
            &reqwest::Client::new(),
            "announce-token",
            &base_url,
            "123",
            &primary_message,
            minimal_message,
            Some("dispatch-length-fallback"),
        )
        .await
        .unwrap();

        server.abort();

        assert_eq!(outcome.message_id, "message-minimal");
        assert_eq!(outcome.delivery.status, "fallback");
        assert_eq!(outcome.delivery.dispatch_id, "dispatch-length-fallback");
        assert_eq!(
            outcome.delivery.correlation_id.as_deref(),
            Some("dispatch:dispatch-length-fallback")
        );
        assert_eq!(
            outcome.delivery.semantic_event_id.as_deref(),
            Some("dispatch:dispatch-length-fallback:notify")
        );
        assert_eq!(outcome.delivery.target_channel_id.as_deref(), Some("123"));
        assert_eq!(
            outcome.delivery.message_id.as_deref(),
            Some("message-minimal")
        );
        assert_eq!(
            outcome.delivery.fallback_kind.as_deref(),
            Some("MinimalFallback")
        );

        let guard = state.lock().unwrap();
        assert_eq!(guard.calls, 2);
        assert_eq!(
            guard.posted_messages,
            vec![primary_message, minimal_message.to_string()]
        );
    }

    const PARENT: u64 = 8118_301;
    const THREAD: &str = "8118302";

    #[tokio::test]
    async fn s2b1_duplicate_archive_requires_confirmed_tmux_parent_and_legacy_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        crate::services::discord::install_engine_probes();
        let database = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = database.connect_and_migrate().await;
        let patches = Arc::new(AtomicUsize::new(0));
        let api = Router::new()
            .route(
                "/channels/{thread}",
                get(|| async {
                    Json(json!({
                        "parent_id": PARENT.to_string(),
                        "thread_metadata": {"archived": false}
                    }))
                })
                .patch(|State(count): State<Arc<AtomicUsize>>| async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::OK
                }),
            )
            .with_state(patches.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async { axum::serve(listener, api).await.unwrap() });
        let client = reqwest::Client::new();
        let candidates = [THREAD.to_string()];
        let archive = || {
            archive_duplicate_slot_threads(
                &client,
                "test",
                &base,
                Some(&pool),
                PARENT,
                "keep",
                &candidates,
            )
        };
        {
            let _boot = crate::config::session_hosts::force_for_test(Some("local"), &[]);
            archive().await;
            assert_eq!(patches.load(Ordering::SeqCst), 1, "legacy control");
        }
        {
            let _boot =
                crate::config::session_hosts::force_for_test(Some("local"), &[(PARENT, "local")]);
            archive().await;
            assert_eq!(patches.load(Ordering::SeqCst), 1, "rowless child of Herdr");
        }
        {
            use crate::services::session_host::surface_policy::{
                Relation, force_relation_for_test,
            };
            let _boot = crate::config::session_hosts::force_for_test(Some("local"), &[]);
            let _relation = force_relation_for_test(PARENT, Relation::Unresolved);
            archive().await;
            assert_eq!(patches.load(Ordering::SeqCst), 1, "unknown parent policy");
        }
        let _boot = crate::config::session_hosts::force_for_test(Some("local"), &[]);
        let owner = crate::db::dispatched_sessions::hosted_execution::HostedOwner {
            provider: "claude".into(),
            discord_token_hash: "duplicate-archive-token".into(),
            channel_id: THREAD.into(),
            logical_key: "duplicate-archive-child".into(),
            owner_node: "local".into(),
            runtime_root: "/fixture".into(),
        };
        let nonce = "6a62d697beb64bc48ec07484d99d7962";
        let execution = crate::db::dispatched_sessions::hosted_execution::HostedExecution::pending(
            owner.clone(),
            nonce.into(),
            crate::db::dispatched_sessions::hosted_execution::SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: owner.channel_id.clone(),
                provider: owner.provider.clone(),
                logical_key: owner.logical_key.clone(),
                execution_nonce: nonce.into(),
                initial_source: None,
                baseline_event_seq: None,
            },
        );
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, thread_channel_id, hosted_execution) VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, $4, $5)")
            .bind(&owner.logical_key)
            .bind(&owner.provider)
            .bind(&owner.discord_token_hash)
            .bind(&owner.channel_id)
            .bind(serde_json::to_value(execution).unwrap())
            .execute(&pool).await.unwrap();
        archive().await;
        assert_eq!(
            patches.load(Ordering::SeqCst),
            1,
            "Herdr row under a Tmux parent"
        );

        server.abort();
        pool.close().await;
        database.drop().await;
    }
}

mod issue_announcements_tests {
    use crate::services::issue_announcements::*;
    use chrono::{DateTime, Utc};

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

    #[test]
    fn renders_active_card_with_agent_and_timestamp() {
        let created_at = DateTime::parse_from_rfc3339("2026-04-29T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let rendered = render_active_card(1331, "Lifecycle", Some("project-agentdesk"), created_at);

        assert!(rendered.contains("📋 **새 이슈 #1331** — Lifecycle"));
        assert!(rendered.contains("> 상태: 🟡 open"));
        assert!(rendered.contains("> 담당: agent:project-agentdesk"));
        assert!(rendered.contains("> 발행: <t:1777420800:R>"));
    }

    #[test]
    fn renders_completed_card_for_pr_merge() {
        let created_at = DateTime::parse_from_rfc3339("2026-04-29T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let row = IssueAnnouncementRow {
            title: "Lifecycle".to_string(),
            channel_id: "123".to_string(),
            message_id: "456".to_string(),
            created_at,
        };
        let event = IssueCompletionEvent {
            repo: "owner/repo".to_string(),
            issue_number: 1331,
            title: Some("Lifecycle".to_string()),
            kind: IssueCompletionKind::Merged,
            pr_number: Some(1410),
            pr_url: Some("https://github.com/owner/repo/pull/1410".to_string()),
        };

        let rendered = render_completed_card("Lifecycle", &row, &event);

        assert!(rendered.contains("✅ **#1331 완료** — Lifecycle"));
        assert!(rendered.contains("> 머지: PR #1410 https://github.com/owner/repo/pull/1410"));
    }
}
