use super::*;
use crate::config::{Config, decision_gate::DecisionGateConfig};
use crate::server::routes::{AppState, api_router_with_dashboard_access, auth::loopback_peer};
use crate::services::decision_gate::DecisionGate;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
    routing::post,
};
use std::sync::Arc;
use tower::ServiceExt;

const PRIMARY: &str = "decision-api-primary-fixture";
const FALLBACK: &str = "decision-api-fallback-fixture";
const TEST: &str = "server::routes::decision_api::tests::decision_http_contract";
const PROBE: &str = "ADK_TEST_DECISION_HTTP";

fn app() -> Router {
    let mut config = Config::default();
    config.server.auth_token = Some("decision-api-server-fixture".into());
    let state = AppState {
        engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
        config: Arc::new(config),
        pg_pool: None,
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: None,
    };
    let access = crate::server::dashboard_auth::DashboardAccess::new(&state.config);
    Router::new().nest("/api", api_router_with_dashboard_access(state, access))
}

async fn call(app: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("authorization", "Bearer decision-api-server-fixture")
        .body(Body::from(body.to_string()))
        .unwrap();
    request.extensions_mut().insert(loopback_peer());
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn choice(state: Value) -> Value {
    json!({
        "format": "choice", "question": "Which option fits the state?",
        "options": [["a", "First"], ["b", "Second"]], "state": state
    })
}

async fn provider(headers: HeaderMap, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    let question = &body["questions"]["q"];
    let text = body["input"][0]["text"].as_str().unwrap();
    let key = headers["x-goog-api-key"].to_str().unwrap();
    assert_eq!(body["model"], "gemini-decision-1");
    assert!(question["instructions"].as_str().is_some());
    if let Ok(status) = text.parse::<u16>() {
        if key == PRIMARY {
            let error = if status == 400 {
                json!({"error": {"details": [{"reason": "API_KEY_INVALID"}]}})
            } else {
                json!({})
            };
            return (StatusCode::from_u16(status).unwrap(), Json(error));
        }
        assert_eq!(key, FALLBACK);
    } else {
        assert_eq!(key, PRIMARY);
    }
    let answer = match question["type"].as_str().unwrap() {
        "choice" => {
            assert_eq!(question["criteria"], json!({"a":"First", "b":"Second"}));
            json!({"type":"choice", "choice":"a", "probabilities":{"a":0.75, "b":0.25}})
        }
        "score" => {
            assert_eq!(text, "scored");
            assert_eq!(question["criteria"], json!(["low", "high"]));
            json!({"type":"score", "score":0.75, "probabilities":{"0":0.25, "1":0.75}})
        }
        "noul" => {
            assert_eq!(text, r#"{"ready":true}"#);
            assert_eq!(question["criteria"], json!({"true_description":"Ready"}));
            json!({"type":"noul", "noul":0.75})
        }
        other => panic!("unexpected provider format {other}"),
    };
    let mut answer = answer;
    answer["confidence"] = json!(0.9);
    (
        StatusCode::OK,
        Json(json!({"answers":{"q":answer}, "usage":{"totalInputTokens":12}})),
    )
}

async fn formats_fallback_and_usage(app: &Router) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1beta/decisions", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/v1beta/decisions", post(provider)),
        )
        .await
        .unwrap();
    });
    let gate = DecisionGate::for_test(
        DecisionGateConfig::default(),
        [Some(PRIMARY), Some(FALLBACK)],
        endpoint,
    );
    assert!(gate.install_for_test());

    for (body, answer, probabilities) in [
        (
            choice(json!("selected")),
            json!("a"),
            json!({"a":0.75, "b":0.25}),
        ),
        (
            json!({"format":"score", "question":"How high?", "state":"scored", "levels":["low","high"]}),
            json!(0.75),
            json!({"0":0.25, "1":0.75}),
        ),
        (
            json!({"format":"bool", "question":"Ready?", "state":{"ready":true}, "true_description":"Ready"}),
            json!(true),
            json!({"false":0.25, "true":0.75}),
        ),
    ] {
        assert_eq!(
            call(app, "POST", "/api/decision", body).await,
            (
                StatusCode::OK,
                json!({"answer":answer, "confidence":0.9, "probabilities":probabilities})
            )
        );
    }
    for status in [429, 402, 403, 401, 400] {
        let (actual, body) = call(app, "POST", "/api/decision", choice(json!(status))).await;
        assert_eq!(actual, StatusCode::OK, "provider status {status}: {body}");
        assert_eq!(body["answer"], "a");
    }
    assert_eq!(
        call(app, "POST", "/api/decision", choice(json!(500))).await,
        (
            StatusCode::BAD_GATEWAY,
            json!({"error":"decision_no_answer", "reason":"provider_error"})
        )
    );
    assert_eq!(
        call(app, "POST", "/api/decision", choice(json!(" "))).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error":"decision_no_answer", "reason":"invalid_request"})
        )
    );
    let (_, metrics) = call(app, "GET", "/api/health/detail", Value::Null).await;
    assert_eq!(
        metrics["decision_gate"],
        json!({"calls":9, "input_tokens":96})
    );
    upstream.abort();
}

async fn missing_key_is_disabled(app: &Router) {
    let gate = DecisionGate::for_test(
        DecisionGateConfig::default(),
        [None, None],
        "http://127.0.0.1:1".into(),
    );
    assert!(gate.install_for_test());
    assert_eq!(
        call(app, "POST", "/api/decision", choice(json!("selected"))).await,
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"decision_disabled", "reason":"missing_key"})
        )
    );
    let (_, metrics) = call(app, "GET", "/api/health/detail", Value::Null).await;
    assert_eq!(
        metrics["decision_gate"],
        json!({"calls":0, "input_tokens":0})
    );
}

#[test]
fn decision_http_contract() {
    if let Ok(mode) = std::env::var(PROBE) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let app = app();
                match mode.as_str() {
                    "configured" => formats_fallback_and_usage(&app).await,
                    "missing_key" => missing_key_is_disabled(&app).await,
                    _ => unreachable!(),
                }
            });
        return;
    }
    // Each case gets its own installed gate, just as on server startup.
    for mode in ["configured", "missing_key"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(PROBE, mode)
            .args([TEST, "--exact", "--nocapture"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{mode}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
