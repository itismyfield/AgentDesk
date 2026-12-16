use super::*;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::IntoResponse;
use serde_json::json;
use std::sync::Mutex as CaptureMutex;

use crate::services::discord::test_fixtures::discord_http::MockDiscord;
use crate::test_support::wait::{WAIT_CAP, await_within};

type Calls = Arc<CaptureMutex<Vec<(Method, String, String, serde_json::Value)>>>;

#[tokio::test]
async fn monitoring_status_classifies_discord_rejections_and_preserves_detail() {
    use DispatchMessagePostErrorKind::{MessageTooLong, Other};

    let channel = ChannelId::new(72_281_742);
    let target = channel.to_string();
    let content = "monitoring status";
    for (status, body, kind) in [
        (
            400,
            json!({
                "code": 50035,
                "message": "Invalid Form Body",
                "errors": {"content": {"_errors": [{
                    "code": "BASE_TYPE_MAX_LENGTH",
                    "message": "Must be 2000 or fewer in length."
                }]}}
            }),
            MessageTooLong,
        ),
        (
            403,
            json!({"code": 50001, "message": "Missing Access"}),
            Other,
        ),
    ] {
        let api = await_within(
            MockDiscord::start_with(Arc::new(move |_, _| Some((status, body.clone())))),
            WAIT_CAP,
        )
        .await;
        let raw_error = await_within(
            channel.send_message(&api.http, serenity::CreateMessage::new().content(content)),
            WAIT_CAP,
        )
        .await
        .expect_err("Discord rejected the raw Serenity request");
        assert!(matches!(
            &raw_error,
            serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
                if response.status_code.as_u16() == status
        ));
        let detail = raw_error.to_string();
        let error = classify_discord_post_error(raw_error);
        assert_eq!(error.kind(), kind, "{detail}");
        assert_eq!(error.to_string(), detail);

        let client = MonitoringOutboundClient {
            http: api.http.clone(),
            shared: None,
        };
        let post = await_within(client.post_message(&target, content), WAIT_CAP).await;
        let edit = await_within(client.edit_message(&target, "900001", content), WAIT_CAP).await;
        for (method, result) in [("POST", post), ("PATCH", edit)] {
            let error = result.expect_err("Discord rejected the monitoring request");
            assert_eq!(error.kind(), kind, "{method}: {detail}");
            assert_eq!(error.to_string(), detail, "{method}");
        }
    }
}

struct Recorder(tokio::task::AbortHandle);

impl Drop for Recorder {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn monitoring_description_p2_allowed_mentions_preserve_rendered_text() {
    let api = crate::services::discord::admin_host_guard::tests::Recorder::start().await;
    let channel = ChannelId::new(72_281_741);
    let monitoring = Arc::new(Mutex::new(MonitoringStore::default()));
    monitoring.lock().await.upsert(
        channel.get(),
        "mentions".into(),
        "@everyone @here <@&5678> <@1234>".into(),
    );
    let rendered = format_monitoring_message(&monitoring.lock().await.list(channel.get()))
        .expect("monitoring description renders");

    tokio::time::timeout(
        StdDuration::from_secs(5),
        render_channel_monitoring_from_store(&api.http, &monitoring, None, channel),
    )
    .await
    .expect("monitoring POST finishes")
    .expect("monitoring description delivered");

    let mut writes = api.take();
    writes.retain(|call| !call.starts_with("GET "));
    let [post] = writes.as_slice() else {
        panic!("expected one rendered monitoring POST: {writes:?}");
    };
    let prefix = format!("POST /api/v10/channels/{}/messages ", channel.get());
    let body: serde_json::Value = serde_json::from_str(
        post.strip_prefix(&prefix)
            .expect("captured request is the monitoring POST"),
    )
    .expect("actual monitoring request JSON");
    assert_eq!(body["content"], rendered);
    let content = body["content"].as_str().unwrap();
    assert!(content.contains("@everyone @here ‹@&5678› ‹@1234›"));
    assert_eq!(
        body["allowed_mentions"]["parse"],
        serde_json::json!(["users"])
    );
    assert_eq!(
        monitoring.lock().await.get_rendered_msg(channel.get()),
        Some(900001)
    );
}

#[tokio::test]
async fn monitoring_store_render_posts_and_edits_one_inline_provider_surface() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = ChannelId::new(72_281_701);
    let legacy = 72_281_700;
    let replacement = 72_281_702;
    let calls = Calls::default();
    let captured = calls.clone();
    let app =
        axum::Router::new().fallback(axum::routing::any(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let captured = captured.clone();
                async move {
                    let content = serde_json::from_slice::<serde_json::Value>(&body)
                        .unwrap_or(serde_json::Value::Null);
                    let authorization = headers
                        .get("authorization")
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_string();
                    captured.lock().unwrap().push((
                        method.clone(),
                        uri.path().into(),
                        authorization,
                        content,
                    ));
                    if method == Method::DELETE {
                        return axum::http::StatusCode::NO_CONTENT.into_response();
                    }
                    if method == Method::PATCH
                        && uri.path().ends_with(&format!("/messages/{legacy}"))
                    {
                        return (axum::http::StatusCode::FORBIDDEN, axum::Json(serde_json::json!({
                        "code":50005, "message":"Cannot edit a message authored by another user"
                    }))).into_response();
                    }
                    axum::Json(serde_json::json!({
                    "id":replacement.to_string(), "channel_id":channel.get().to_string(),
                    "content":"inline test response",
                    "author":{"id":"1","username":"provider","discriminator":"0001","avatar":null},
                    "timestamp":"2026-10-23T00:00:00+00:00", "edited_timestamp":null,
                    "tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],
                    "attachments":[],"embeds":[],"pinned":false,"type":0
                })).into_response()
                }
            },
        ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let http = |token| {
        Arc::new(
            serenity::HttpBuilder::new(token)
                .proxy(endpoint.clone())
                .ratelimiter_disabled(true)
                .build(),
        )
    };
    let provider_http = http("offline-provider-monitoring");
    let notify_http = http("offline-notify-monitoring");
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let _recorder = Recorder(server.abort_handle());
    let registry = Arc::new(health::HealthRegistry::new());
    let shared = super::super::make_shared_data_for_tests_with_storage(None);
    shared.settings.write().await.allowed_channel_ids = vec![channel.get()];
    registry.register("claude".into(), shared).await;
    registry
        .set_utility_bot_http_for_tests(
            crate::domain::bot_role::UtilityBotRole::Notify,
            notify_http,
        )
        .await;
    let _rest = super::super::shared_state::test_rest::install(provider_http);
    let monitoring = Arc::new(Mutex::new(MonitoringStore::default()));
    {
        let mut store = monitoring.lock().await;
        store.upsert(
            channel.get(),
            "resident".into(),
            "coord `events`\nnext event".into(),
        );
        store.set_rendered_msg(channel.get(), Some(legacy));
    }

    render_channel_monitoring_from_registry(&monitoring, Some(&registry), channel)
        .await
        .unwrap();
    assert_eq!(
        monitoring.lock().await.get_rendered_msg(channel.get()),
        Some(replacement)
    );
    monitoring.lock().await.upsert(
        channel.get(),
        "resident".into(),
        "latest\nsecond\nthird".into(),
    );
    render_channel_monitoring_from_registry(&monitoring, Some(&registry), channel)
        .await
        .unwrap();
    monitoring.lock().await.remove(channel.get(), "resident");
    render_channel_monitoring_from_registry(&monitoring, Some(&registry), channel)
        .await
        .unwrap();
    assert_eq!(
        monitoring.lock().await.get_rendered_msg(channel.get()),
        None
    );

    let calls = calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .all(|(_, _, auth, _)| auth == "Bot offline-provider-monitoring"),
        "the registry render entrypoint must select the channel provider, never notify: {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|(method, path, _, _)| *method == Method::DELETE
                && path.ends_with(&format!("/messages/{legacy}"))),
        "provider transition must leave the old notify message untouched"
    );
    let writes: Vec<_> = calls
        .iter()
        .filter(|(method, _, _, _)| *method != Method::GET)
        .collect();
    let [old, post, edit, delete] = writes.as_slice() else {
        panic!("expected legacy rejection, replacement, update and delete: {writes:?}");
    };
    let messages = format!("/api/v10/channels/{}/messages", channel.get());
    assert_eq!(old.0, Method::PATCH);
    assert_eq!(old.1, format!("{messages}/{legacy}"));
    assert_eq!(post.0, Method::POST);
    assert_eq!(post.1, messages);
    assert_eq!(edit.0, Method::PATCH);
    assert_eq!(edit.1, format!("{messages}/{replacement}"));
    assert_eq!(delete.0, Method::DELETE);
    assert_eq!(delete.1, format!("{messages}/{replacement}"));
    for body in [&old.3, &post.3, &edit.3] {
        let content = body["content"].as_str().unwrap();
        assert!(
            content.starts_with("-# 👀 ") && super::super::session_notice::is_inline(content),
            "the monitoring registry entrypoint must emit one subtext line: {content}"
        );
    }
    assert!(
        post.3["content"]
            .as_str()
            .unwrap()
            .contains("coord \\`events\\` (+1줄)")
    );
    assert!(
        edit.3["content"]
            .as_str()
            .unwrap()
            .contains("latest (+2줄)")
    );
}
