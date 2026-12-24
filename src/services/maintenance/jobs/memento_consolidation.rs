use std::{future::Future, path::Path, time::Duration};

use anyhow::{Result, anyhow};
use serde_json::{Value, json};

use crate::domain::memory::ResolvedMemorySettings;
use crate::services::memory::{
    MementoBackend, MementoRuntimeConfig, memento_writer_guard::invalidate_writer_receipts,
};

pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub async fn run() -> Result<()> {
    let payload = match (MementoRuntimeConfig::load(), crate::config::runtime_root()) {
        (Ok(config), Some(root)) => {
            Some(consolidate(&config, &root.join("state/memento-writer")).await?)
        }
        _ => None,
    };
    let skip_reason = payload.is_none().then_some("memento not configured");
    let payload = payload.unwrap_or_default();
    let before = extract_count(
        &payload,
        &["before_count", "fragments_before", "totalBefore"],
    )
    .unwrap_or(0);
    let after =
        extract_count(&payload, &["after_count", "fragments_after", "totalAfter"]).unwrap_or(0);
    let savings = before.saturating_sub(after);
    let merged =
        extract_count(&payload, &["merged_count", "merged", "consolidated"]).unwrap_or(savings);
    tracing::info!(
        target: "maintenance",
        job = "memory.memento_consolidation",
        skip_reason,
        before,
        after,
        merged,
        savings,
        "memento_consolidation completed"
    );
    crate::services::observability::events::record_simple(
        "memento_consolidation_completed",
        None,
        None,
        json!({
            "skipped": skip_reason.is_some(),
            "skip_reason": skip_reason,
            "before_count": before,
            "after_count": after,
            "merged_count": merged,
            "savings": savings,
        }),
    );
    Ok(())
}

async fn consolidate(config: &MementoRuntimeConfig, receipt_dir: &Path) -> Result<Value> {
    let backend = MementoBackend::new(ResolvedMemorySettings::default());
    backend
        .ensure_session(config)
        .await
        .map_err(anyhow::Error::msg)?;
    with_receipt_invalidation(config, receipt_dir, || async {
        let result = backend
            .call_tool(config, "memory_consolidate", json!({}))
            .await;
        result
            .map(|result| result.payload)
            .map_err(anyhow::Error::msg)
    })
    .await
}

/// Consolidation can remove or merge facts under other client credentials.
/// Invalidate before dispatch and after every outcome, including a lost reply.
/// A failed pre-invalidation stops maintenance before it can mutate the store.
async fn with_receipt_invalidation<F, Fut>(
    config: &MementoRuntimeConfig,
    receipt_dir: &Path,
    operation: F,
) -> Result<Value>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let invalidate = |stage: &str| {
        invalidate_writer_receipts(receipt_dir, &config.endpoint)
            .map_err(|error| anyhow!("memory_consolidate {stage}-invalidation failed: {error}"))
    };
    invalidate("pre")?;
    let result = operation().await;
    invalidate("post")?;
    result
}

fn extract_count(payload: &Value, keys: &[&str]) -> Option<u64> {
    let nested = ["stats", "summary", "result"]
        .into_iter()
        .filter_map(|parent| payload.get(parent));
    std::iter::once(payload).chain(nested).find_map(|level| {
        keys.iter()
            .find_map(|key| level.get(key).and_then(Value::as_u64))
    })
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    use crate::services::memory::memento_writer_guard::{WriterClaim, writer_fingerprint};

    #[tokio::test]
    async fn maintenance_invalidates_other_credentials_before_and_after_success_or_lost_reply() {
        for lost_reply in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let config = MementoRuntimeConfig {
                endpoint: "https://memento.test/mcp".into(),
                access_key: "maintenance-master-key".into(),
                workspace_override: None,
            };
            let args =
                json!({"content":"Confirmed family fact", "type":"fact", "workspace":"family"});
            let fingerprint = || {
                writer_fingerprint(
                    dir.path(),
                    "https://memento.test",
                    "ordinary-client-key",
                    &args,
                )
                .unwrap()
            };
            let original = fingerprint();
            WriterClaim::acquire_for_test(dir.path(), &original)
                .unwrap()
                .unwrap()
                .complete_for_test()
                .unwrap();
            let mut during_key = String::new();
            let result = with_receipt_invalidation(&config, dir.path(), || async {
                during_key = fingerprint();
                assert_ne!(
                    original, during_key,
                    "pre-invalidation must precede dispatch"
                );
                WriterClaim::acquire_for_test(dir.path(), &during_key)
                    .unwrap()
                    .unwrap()
                    .complete_for_test()
                    .unwrap();
                if lost_reply {
                    Err(anyhow!("fake lost reply after server mutation"))
                } else {
                    Ok(json!({"merged_count":1}))
                }
            })
            .await;
            assert_eq!(result.is_err(), lost_reply);
            let after = fingerprint();
            assert_ne!(
                after, during_key,
                "post-invalidation must run even after response loss"
            );
            assert!(
                WriterClaim::acquire_for_test(dir.path(), &after)
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[tokio::test]
    async fn runtime_hygiene_memento_sends_empty_consolidation_arguments() {
        let app = axum::Router::new().route(
            "/mcp",
            axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
                let reply = if body["method"] == "initialize" {
                    json!({"result":{}})
                } else if body["params"] == json!({"name":"memory_consolidate", "arguments":{}}) {
                    json!({"result":{"content":[{"text":"{\"merged_count\":1}"}]}})
                } else {
                    json!({"error":{"message":"unexpected consolidation arguments"}})
                };
                ([("MCP-Session-Id", "test-session")], axum::Json(reply))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let temp = tempfile::tempdir().unwrap();
        let config = MementoRuntimeConfig {
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
            access_key: "test-key".into(),
            workspace_override: None,
        };
        let server = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
        let response = consolidate(&config, temp.path()).await;
        server.abort();
        assert_eq!(response.unwrap(), json!({"merged_count":1}));
    }

    #[tokio::test]
    async fn consolidation_does_not_replay_after_ambiguous_commit() {
        use axum::{Json, http::StatusCode, routing::post};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        for failure in [StatusCode::INTERNAL_SERVER_ERROR, StatusCode::OK] {
            let commits = Arc::new(AtomicUsize::new(0));
            let server_commits = commits.clone();
            let app = axum::Router::new().route(
                "/mcp",
                post(move |Json(body): Json<Value>| async move {
                    let (status, reply) = if body["method"] == "initialize" {
                        (StatusCode::OK, json!({"result":{}}))
                    } else {
                        server_commits.fetch_add(1, Ordering::SeqCst);
                        (
                            failure,
                            json!({"error":{"message":"session expired after write"}}),
                        )
                    };
                    (status, [("MCP-Session-Id", "test-session")], Json(reply))
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let temp = tempfile::tempdir().unwrap();
            let config = MementoRuntimeConfig {
                endpoint: format!("http://{}", listener.local_addr().unwrap()),
                access_key: "test-key".into(),
                workspace_override: None,
            };
            let server = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
            let result = consolidate(&config, temp.path()).await;
            server.abort();
            assert!(result.is_err());
            assert_eq!(
                commits.load(Ordering::SeqCst),
                1,
                "consolidation committed more than once after {failure}"
            );
        }
    }

    #[tokio::test]
    async fn maintenance_receipt_failure_stops_before_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let receipt_dir = dir.path().join("file");
        std::fs::write(&receipt_dir, "not a directory").unwrap();
        let config = MementoRuntimeConfig {
            endpoint: "https://memento.test/mcp".into(),
            access_key: "test-only-key".into(),
            workspace_override: None,
        };
        let called = std::cell::Cell::new(false);
        let result = with_receipt_invalidation(&config, &receipt_dir, || async {
            called.set(true);
            Ok(json!({}))
        })
        .await;
        assert!(result.unwrap_err().to_string().contains("pre-invalidation"));
        assert!(!called.get());
    }
}
