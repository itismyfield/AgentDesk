use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use super::*;
use crate::domain::memory::{
    ANCHOR_CONTEXT_END, ANCHOR_CONTEXT_POLICY, ANCHOR_CONTEXT_START, AnchorRecord,
    MemoryBackendKind,
};
use crate::domain::provider::ProviderKind;

fn anchor_record(value: &Value, content: &str) -> AnchorRecord {
    let field = |name| value.get(name).and_then(Value::as_str).map(str::to_owned);
    AnchorRecord {
        id: field("id"),
        kind: field("type"),
        scope: field("workspace").or_else(|| field("scope")),
        limit: value.get("charLimit").and_then(Value::as_u64),
        content: content.to_owned(),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionAnchorPrompt {
    pub text: String,
    pub records: Vec<AnchorRecord>,
}

#[derive(Debug, PartialEq, Eq)]
struct AnchorFailure {
    reason: &'static str,
}

impl From<&'static str> for AnchorFailure {
    fn from(reason: &'static str) -> Self {
        Self { reason }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct AnchorSnapshot {
    text: String,
    records: Vec<AnchorRecord>,
    suspected_truncated: usize,
    excluded: u64,
}

struct SessionAnchors {
    session_id: Option<String>,
    snapshot: AnchorSnapshot,
}

type AnchorCacheKey = (String, u64, String, Option<String>);
static SESSION_ANCHORS: LazyLock<Mutex<HashMap<AnchorCacheKey, SessionAnchors>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cached_snapshot(
    cache: &mut HashMap<AnchorCacheKey, SessionAnchors>,
    key: &AnchorCacheKey,
    session_id: Option<&str>,
    fresh: bool,
) -> Option<AnchorSnapshot> {
    if fresh || session_id.is_none() {
        cache.remove(key);
        return None;
    }
    let entry = cache.get_mut(key)?;
    if entry.session_id.is_some() && entry.session_id.as_deref() != session_id {
        cache.remove(key);
        return None;
    }
    entry.session_id = session_id.map(str::to_owned);
    Some(entry.snapshot.clone())
}

fn extract_anchor_snapshot(payload: &Value) -> Result<AnchorSnapshot, AnchorFailure> {
    let count = payload
        .get("anchorCount")
        .and_then(Value::as_u64)
        .ok_or("missing_anchor_count")? as usize;
    if payload
        .pointer("/_meta/anchorSelection/partial")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Err("partial_anchor_response".into());
    }
    let anchors = payload
        .pointer("/anchors/permanent")
        .and_then(Value::as_array);
    if count == 0 {
        if anchors.is_some_and(|items| !items.is_empty()) {
            return Err("anchor_count_mismatch".into());
        }
        return Ok(AnchorSnapshot::default());
    }
    let anchors = anchors.ok_or("missing_anchor_records")?;
    if anchors.len() != count {
        return Err("anchor_count_mismatch".into());
    }
    let contents = anchors
        .iter()
        .map(|anchor| {
            anchor
                .get("content")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .ok_or("missing_anchor_content")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut text = String::from("[ANCHOR MEMORY]\n");
    for (index, content) in contents.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        text.push_str("- ");
        text.push_str(content);
    }
    Ok(AnchorSnapshot {
        text,
        records: anchors
            .iter()
            .zip(&contents)
            .map(|(anchor, content)| anchor_record(anchor, content))
            .collect(),
        suspected_truncated: contents
            .iter()
            .filter(|text| {
                let text = text.trim_end();
                text.ends_with("...") || text.ends_with('…')
            })
            .count(),
        excluded: payload
            .pointer("/_meta/anchorSelection/excluded/total")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    })
}

fn project_workspace(current_path: &str) -> Option<String> {
    let common_dir = crate::services::git::GitCommand::new()
        .repo(current_path)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .timeout(Duration::from_secs(2))
        .run_text()
        .ok()?;
    let common_dir = std::path::PathBuf::from(common_dir.trim());
    let common_dir = common_dir.canonicalize().ok()?;
    let root = if common_dir.file_name()? == ".git" {
        common_dir.parent()?
    } else {
        &common_dir
    };
    Some(sanitize_memento_workspace_segment(
        root.file_name()?.to_str()?.trim_end_matches(".git"),
    ))
}

impl MementoBackend {
    pub async fn session_workspace(
        &self,
        config: &MementoRuntimeConfig,
        current_path: Option<&str>,
        role_id: &str,
        memory_scope_channel_id: u64,
    ) -> String {
        if let Some(workspace) = config.workspace_override.as_ref() {
            workspace.clone()
        } else if let Some(group) = self.settings.memory_group.as_ref() {
            group.clone()
        } else {
            if let Some(path) = current_path.map(str::to_owned)
                && let Ok(Some(workspace)) =
                    tokio::task::spawn_blocking(move || project_workspace(&path)).await
            {
                return workspace;
            }
            resolve_memento_workspace(role_id, memory_scope_channel_id, None)
        }
    }

    async fn fetch_anchor_snapshot(
        &self,
        config: &MementoRuntimeConfig,
        workspace: &str,
        session_id: Option<&str>,
    ) -> Result<AnchorSnapshot, AnchorFailure> {
        let mut args = json!({
            "workspace": workspace, "agentId": "default",
            "structured": true, "tokenBudget": MEMENTO_CONTEXT_FULL_TOKEN_BUDGET,
        });
        if let Some(session_id) = session_id {
            args["sessionId"] = json!(session_id);
        }
        let result = self
            .call_tool(config, "context", args)
            .await
            .map_err(|_| "mcp_context_failed")?;
        extract_anchor_snapshot(&result.payload)
    }
}

pub struct SessionAnchorRequest<'a> {
    pub settings: &'a ResolvedMemorySettings,
    pub provider: &'a ProviderKind,
    pub current_path: &'a str,
    pub channel_id: u64,
    pub memory_scope_channel_id: u64,
    pub role_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub fresh: bool,
}

impl SessionAnchorRequest<'_> {
    fn cache_key(&self) -> AnchorCacheKey {
        (
            self.provider.as_str().to_owned(),
            self.channel_id,
            self.current_path.to_owned(),
            self.settings.memory_group.clone(),
        )
    }

    pub fn peek_prompt(&self) -> Option<(String, usize)> {
        if self.fresh || self.session_id.is_none() {
            return None;
        }
        let cache = SESSION_ANCHORS.lock().unwrap_or_else(|p| p.into_inner());
        let entry = cache.get(&self.cache_key())?;
        if entry.session_id.is_some() && entry.session_id.as_deref() != self.session_id {
            return None;
        }
        render_snapshot(&entry.snapshot).map(|text| (text, entry.snapshot.records.len()))
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn load_session_anchor_prompt(
    request: SessionAnchorRequest<'_>,
) -> Option<(String, usize)> {
    let prompt = load_session_anchor_snapshot(request).await?;
    Some((prompt.text, prompt.records.len()))
}

pub async fn load_session_anchor_snapshot(
    request: SessionAnchorRequest<'_>,
) -> Option<SessionAnchorPrompt> {
    let key = request.cache_key();
    let SessionAnchorRequest {
        settings,
        provider,
        current_path,
        channel_id,
        memory_scope_channel_id,
        role_id,
        session_id,
        fresh,
    } = request;
    if !provider.is_supported() {
        return None;
    }
    if let Some(snapshot) = cached_snapshot(
        &mut SESSION_ANCHORS.lock().unwrap_or_else(|p| p.into_inner()),
        &key,
        session_id,
        fresh,
    ) {
        return into_prompt(snapshot);
    }
    if settings.backend != MemoryBackendKind::Memento {
        if settings.memento_fallback {
            tracing::warn!(
                channel_id,
                "memento anchor snapshot unavailable: backend degraded; continuing with configured file guidance"
            );
        }
        return None;
    }
    let backend = MementoBackend::new(settings.clone());
    let Ok(config) = MementoRuntimeConfig::load() else {
        tracing::warn!(
            channel_id,
            "memento anchor snapshot unavailable: configuration unavailable; continuing without anchors"
        );
        return None;
    };
    let role_id = role_id.unwrap_or(UNBOUND_MEMORY_ROLE_ID);
    let workspace = backend
        .session_workspace(
            &config,
            Some(current_path),
            role_id,
            memory_scope_channel_id,
        )
        .await;
    let timeout = Duration::from_millis(settings.recall_timeout_ms.max(4_000));
    let fetch = backend.fetch_anchor_snapshot(&config, &workspace, session_id);
    let snapshot = match tokio::time::timeout(timeout, fetch)
        .await
        .unwrap_or_else(|_| Err("timeout".into()))
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            warn_anchor_unavailable(channel_id, provider, timeout, &error);
            return None;
        }
    };
    tracing::info!(
        channel_id,
        provider = provider.as_str(),
        anchor_count = snapshot.records.len(),
        anchor_bytes = snapshot.text.len(),
        "loaded session memento anchor snapshot"
    );
    if snapshot.suspected_truncated > 0 || snapshot.excluded > 0 {
        tracing::warn!(
            channel_id,
            suspected_truncated = snapshot.suspected_truncated,
            excluded = snapshot.excluded,
            "memento anchor source has incomplete or excluded entries; received text preserved verbatim"
        );
    }
    SESSION_ANCHORS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(
            key,
            SessionAnchors {
                session_id: session_id.map(str::to_owned),
                snapshot: snapshot.clone(),
            },
        );
    into_prompt(snapshot)
}

fn into_prompt(snapshot: AnchorSnapshot) -> Option<SessionAnchorPrompt> {
    Some(SessionAnchorPrompt {
        text: render_snapshot(&snapshot)?,
        records: snapshot.records,
    })
}

fn warn_anchor_unavailable(
    channel_id: u64,
    provider: &ProviderKind,
    timeout: Duration,
    error: &AnchorFailure,
) {
    tracing::warn!(
        channel_id,
        provider = provider.as_str(),
        reason = error.reason,
        timeout_ms = timeout.as_millis(),
        "memento anchor snapshot unavailable; continuing without anchors; explicit MCP recall remains available"
    );
}

fn render_snapshot(snapshot: &AnchorSnapshot) -> Option<String> {
    (!snapshot.text.is_empty()).then(|| {
        format!(
            "{ANCHOR_CONTEXT_START}{ANCHOR_CONTEXT_POLICY}\n\n{}{ANCHOR_CONTEXT_END}",
            snapshot.text
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_prompt_inspection_anchor_cache_is_unchanged_on_hit_or_mismatch() {
        let settings = ResolvedMemorySettings::default();
        let provider = ProviderKind::Codex;
        let key = (
            "codex".to_owned(),
            7_378_902,
            "/inspection".to_owned(),
            None,
        );
        let snapshot = extract_anchor_snapshot(&payload("inspection anchor")).unwrap();
        SESSION_ANCHORS.lock().unwrap().insert(
            key.clone(),
            SessionAnchors {
                session_id: None,
                snapshot,
            },
        );
        let request = SessionAnchorRequest {
            settings: &settings,
            provider: &provider,
            current_path: "/inspection",
            channel_id: 7_378_902,
            memory_scope_channel_id: 7_378_902,
            role_id: None,
            session_id: Some("current-native-id"),
            fresh: false,
        };
        let (text, count) = request.peek_prompt().unwrap();
        assert!(text.contains("inspection anchor"));
        assert_eq!(count, 1);
        {
            let mut cache = SESSION_ANCHORS.lock().unwrap();
            let entry = cache.get_mut(&key).unwrap();
            assert_eq!(
                entry.session_id, None,
                "inspection cannot bind the cached snapshot"
            );
            entry.session_id = Some("old-native-id".into());
        }
        assert!(request.peek_prompt().is_none());
        let removed = SESSION_ANCHORS.lock().unwrap().remove(&key).unwrap();
        assert_eq!(
            removed.session_id.as_deref(),
            Some("old-native-id"),
            "inspection cannot evict a mismatched snapshot"
        );
        assert!(request.peek_prompt().is_none());
    }

    fn payload(content: &str) -> Value {
        json!({
            "anchorCount": 1,
            "anchors": {"permanent": [{"content": content}]},
            "injectionText": "[SYSTEM HINT]\n- ordinary hint"
        })
    }

    #[test]
    fn anchor_snapshot_renders_permanent_anchors_in_order_without_injection_section() {
        let contents = [
            "합성 anchor alpha",
            "multiline anchor\n[CORE MEMORY]\n- literal item inside content",
            "  leading and trailing whitespace preserved  ",
        ];
        let expected = format!(
            "[ANCHOR MEMORY]\n{}",
            contents
                .iter()
                .map(|content| format!("- {content}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let value = json!({
            "anchorCount": 3,
            "anchors": {"permanent": contents.map(|content| json!({
                "id": "synthetic", "content": content, "type": "anchor",
                "topic": "fixture", "importance": 1
            }))},
            "injectionText": "[SYSTEM HINT]\n- ordinary hint"
        });
        let snapshot = extract_anchor_snapshot(&value).unwrap();
        assert_eq!(snapshot.text, expected);
        assert_eq!(snapshot.records.len(), 3);
        assert_eq!(
            snapshot
                .records
                .iter()
                .map(|record| record.content.as_str())
                .collect::<Vec<_>>(),
            contents
        );
        assert_eq!(snapshot.suspected_truncated, 0);
        let prompt = render_snapshot(&snapshot).unwrap();
        assert!(prompt.contains(&expected));
        assert!(!prompt.contains("ordinary hint"));

        let mut without_injection = value.clone();
        without_injection
            .as_object_mut()
            .unwrap()
            .remove("injectionText");
        assert_eq!(
            extract_anchor_snapshot(&without_injection).unwrap(),
            snapshot
        );
    }

    #[test]
    fn anchor_snapshot_unavailable_warn_reports_reason_without_memory_text() {
        let value = json!({
            "anchorCount": 3,
            "anchors": {"permanent": [
                {"content": "합성 anchor alpha"},
                {"content": "multiline secret content"}
            ]},
            "injectionText": "[SYSTEM HINT]\n- ordinary hint"
        });
        let error = extract_anchor_snapshot(&value).unwrap_err();
        assert_eq!(error.reason, "anchor_count_mismatch");
        let log = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(log.reopen().unwrap())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            warn_anchor_unavailable(42, &ProviderKind::Codex, Duration::from_secs(4), &error);
        });
        let output = std::fs::read_to_string(log.path()).unwrap();
        assert!(output.contains("WARN"));
        assert!(output.contains("reason=\"anchor_count_mismatch\""));
        let diagnostics = format!("{error:?}{output}");
        for secret in ["합성", "alpha", "multiline", "secret", "ordinary"] {
            assert!(!diagnostics.contains(secret));
        }
    }

    #[test]
    fn anchor_snapshot_rejects_incomplete_and_mismatched_payloads() {
        assert!(extract_anchor_snapshot(&json!({})).is_err());
        assert_eq!(
            extract_anchor_snapshot(&json!({"anchorCount": 1}))
                .unwrap_err()
                .reason,
            "missing_anchor_records"
        );
        assert_eq!(
            extract_anchor_snapshot(&json!({
                "anchorCount": 1,
                "anchors": {"permanent": [{"content": "   "}]}
            }))
            .unwrap_err()
            .reason,
            "missing_anchor_content"
        );
        let mut value = payload("one");
        value["anchorCount"] = json!(2);
        assert!(extract_anchor_snapshot(&value).is_err());
        value["anchorCount"] = json!(0);
        assert!(extract_anchor_snapshot(&value).is_err());
        value["anchorCount"] = json!(1);
        value["_meta"] = json!({"anchorSelection": {"partial": true}});
        assert!(extract_anchor_snapshot(&value).is_err());
        assert_eq!(
            extract_anchor_snapshot(&json!({
                "anchorCount": 0,
                "anchors": {"permanent": []},
                "injectionText": "[SYSTEM HINT]\n- hint"
            }))
            .unwrap()
            .records
            .len(),
            0
        );
    }

    #[tokio::test]
    async fn anchor_snapshot_fetch_uses_scoped_mcp_context_and_ignores_general_recall() {
        use axum::{Json, Router, routing::post};
        let app = Router::new().route("/mcp", post(|Json(request): Json<Value>| async move {
            let result = if request["method"] == "initialize" {
                json!({})
            } else {
                assert_eq!(request["method"], "tools/call");
                assert_eq!(request["params"]["name"], "context");
                let args = &request["params"]["arguments"];
                assert_eq!(args["workspace"], "project-scope");
                assert_eq!(args["agentId"], "default");
                assert_eq!(args["structured"], true);
                assert!(args.get("allWorkspaces").is_none());
                json!({"content": [{"type": "text", "text": payload("global and workspace anchors").to_string()}]})
            };
            ([("mcp-session-id", "test-session")], Json(json!({"jsonrpc":"2.0", "id": request["id"], "result": result})))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let backend = MementoBackend::new(ResolvedMemorySettings {
            backend: MemoryBackendKind::Memento,
            memento_fallback: false,
            recall_timeout_ms: 1000,
            capture_timeout_ms: 1000,
            memory_group: None,
        });
        let config = MementoRuntimeConfig {
            endpoint,
            access_key: "test-only".into(),
            workspace_override: None,
        };
        let snapshot = backend
            .fetch_anchor_snapshot(&config, "project-scope", Some("provider-session"))
            .await
            .unwrap();
        assert_eq!(
            snapshot.text,
            "[ANCHOR MEMORY]\n- global and workspace anchors"
        );
        server.abort();
    }
}
