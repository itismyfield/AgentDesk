//! Local receipts for model-owned MCP writes, spanning Pre/Post hook processes.
//! No fragment content is retained and no remote memory is read or mutated.
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::services::memory::memento_writer_guard::{
    invalidate_writer_receipts, writer_fingerprint,
};

const AGY: &str = "antigravity";

struct ReceiptStore<'a> {
    dir: &'a Path,
    endpoint: &'a str,
    identity: &'a str,
}

/// Only confirmed remember/reflect duplicates are write gates. Store mutations
/// always pass and invalidate old receipts, including on uncertain outcomes.
pub(super) fn observe(
    provider: &str,
    event: &str,
    session: &str,
    payload: &Value,
) -> Option<String> {
    let provider = provider.trim().to_ascii_lowercase();
    let agy_payload = (provider == AGY)
        .then(|| agy_mcp_payload(payload))
        .flatten();
    let payload = agy_payload.as_ref().unwrap_or(payload);
    if !is_write(payload) || !matches!(provider.as_str(), "claude" | "codex" | AGY) {
        return None;
    }
    if !event.eq_ignore_ascii_case("PreToolUse") && !event.eq_ignore_ascii_case("PostToolUse") {
        return None;
    }
    let Some(root) = crate::config::runtime_root() else {
        tracing::warn!("Memento writer receipt directory unavailable; allowing managed MCP write");
        return None;
    };
    // The model's managed MCP can use a different server/tenant from the
    // backend adapter. Unknown provider-global config must not false-dedup
    // a genuine fact against another server's receipts.
    let (endpoint, identity) = crate::services::mcp_config::managed_memento_hook_identity()?;
    let dir = root.join("state/memento-writer");
    observe_at(
        ReceiptStore {
            dir: &dir,
            endpoint: &endpoint,
            identity: &identity,
        },
        &provider,
        event,
        session,
        payload,
    )
}

pub fn observe_agy_result(session: &str, update: &Value) {
    let completed = update["status"] == "completed";
    let payload = json!({
        "toolCall": {
            "id": update["toolCallId"],
            "name": update["name"],
            "args": update["rawInput"],
        },
        "tool_response": completed.then_some(&update["rawOutput"]),
    });
    observe(AGY, "PostToolUse", session, &payload);
}

fn agy_mcp_payload(payload: &Value) -> Option<Value> {
    let call = &payload["toolCall"];
    let args = &call["args"];
    if call["name"] != "call_mcp_tool" {
        return None;
    }
    let (server, tool) = (args["ServerName"].as_str()?, args["ToolName"].as_str()?);
    Some(json!({
        "tool_name": format!("mcp__{server}__{tool}"),
        "tool_use_id": call["id"],
        "tool_input": args["Arguments"],
        "tool_response": payload["tool_response"],
    }))
}

fn tool_name(payload: &Value) -> String {
    payload
        .get("tool_name")
        .or_else(|| payload.get("toolName"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn is_mutation(payload: &Value) -> bool {
    matches!(
        tool_name(payload).as_str(),
        "mcp__memento__amend"
            | "memento.amend"
            | "memento/amend"
            | "mcp__memento__forget"
            | "memento.forget"
            | "memento/forget"
            | "mcp__memento__memory_consolidate"
            | "memento.memory_consolidate"
            | "memento/memory_consolidate"
            | "mcp__memento__session_rotate"
            | "memento.session_rotate"
            | "memento/session_rotate"
    )
}

fn is_write(payload: &Value) -> bool {
    let name = tool_name(payload);
    is_mutation(payload)
        || matches!(
            name.as_str(),
            "mcp__memento__remember"
                | "memento.remember"
                | "memento/remember"
                | "mcp__memento__reflect"
                | "memento.reflect"
                | "memento/reflect"
        )
}

fn observe_at(
    store: ReceiptStore<'_>,
    provider: &str,
    event: &str,
    session: &str,
    payload: &Value,
) -> Option<String> {
    if !is_write(payload) {
        return None;
    }
    let pre = event.eq_ignore_ascii_case("PreToolUse");
    if !pre && !event.eq_ignore_ascii_case("PostToolUse") {
        return None;
    }
    let result = process(store, provider, pre, session, payload);
    match result {
        Ok(reason) => reason.map(|reason| deny(provider, reason)),
        // Local observation failure does not establish a duplicate. Preserve
        // normal writes instead of making disk/payload problems a tool ban.
        Err(error) => {
            tracing::warn!(%error, "Memento writer receipt observation failed; allowing MCP write");
            None
        }
    }
}

fn deny(provider: &str, reason: &str) -> String {
    if provider == AGY {
        return json!({"decision": "deny", "reason": reason}).to_string();
    }
    // Claude and Codex (verified against rust-v0.155.1 output_parser.rs)
    // accept this contract with a nonempty permissionDecisionReason.
    json!({"hookSpecificOutput": {"hookEventName":"PreToolUse", "permissionDecision":"deny", "permissionDecisionReason":reason}}).to_string()
}

fn process(
    store: ReceiptStore<'_>,
    provider: &str,
    pre: bool,
    session: &str,
    payload: &Value,
) -> Result<Option<&'static str>, String> {
    let ReceiptStore {
        dir,
        endpoint,
        identity,
    } = store;
    let owner = payload
        .get("tool_use_id")
        .or_else(|| payload.get("toolUseId"))
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .map(|id| {
            let call = json!([provider, session, id]).to_string();
            format!("{:x}", Sha256::digest(call.as_bytes()))
        });
    if is_mutation(payload) {
        // Pre invalidates already confirmed writes; Post invalidates writes
        // confirmed while the mutation was in flight. Neither event denies.
        let phase = if pre { "pre" } else { "post" };
        let applied = owner
            .filter(|_| provider == AGY)
            .map(|owner| (dir.join(format!("{owner}.{phase}")), owner));
        if applied.as_ref().is_some_and(|(path, _)| path.exists()) {
            return Ok(None);
        }
        invalidate_writer_receipts(dir, endpoint)?;
        if let Some((path, owner)) = applied {
            publish_receipt(dir, &path, &owner)?;
        }
        return Ok(None);
    }
    let args = payload
        .get("tool_input")
        .or_else(|| payload.get("toolInput"))
        .ok_or("missing tool_input")?;
    let mut args = if let Some(text) = args.as_str() {
        serde_json::from_str(text).map_err(|_| "invalid tool_input")?
    } else {
        args.clone()
    };
    if !args.is_object() {
        return Err("invalid tool_input object".into());
    }
    let owner = owner.ok_or("missing tool_use_id")?;
    if session.trim().is_empty() {
        return Err("missing session_id".into());
    }
    if args.get("scope").and_then(Value::as_str) == Some("session")
        && args
            .get("sessionId")
            .and_then(Value::as_str)
            .is_none_or(|id| id.trim().is_empty())
    {
        // Provider session is only fingerprint metadata; never rewrite the
        // dispatched MCP arguments. Equal facts in distinct sessions are new.
        args["sessionId"] = json!(["agentdesk-provider-session", provider, session]);
    }
    let mut key = writer_fingerprint(dir, endpoint, identity, &args)?;
    if tool_name(payload).ends_with("reflect") {
        key = format!("{:x}", Sha256::digest(format!("reflect:{key}").as_bytes()));
    }
    let pending = dir.join(format!("{owner}.pending"));
    let confirmed = dir.join(format!("{key}.confirmed"));
    if pre {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        if provider == AGY && pending.exists() {
            return Ok(None);
        }
        // A PreToolUse callback does not prove dispatch: a later permission
        // decision or cancellation may prevent it. Only confirmed writes may
        // block the next invocation. Per-invocation observations preserve Post
        // correlation without permanently suppressing a genuinely new fact.
        if read_receipt(&confirmed)
            .ok()
            .is_some_and(|owner| valid_owner(&owner))
        {
            return Ok(Some(
                "This same Memento write payload was already stored successfully. No new knowledge is present. Skip this write; use amend only for a real correction or remember for genuinely new information.",
            ));
        }
        match create_receipt(&pending) {
            Ok(mut file) => {
                file.write_all(key.as_bytes())
                    .and_then(|_| file.sync_all())
                    .map_err(|e| e.to_string())?;
                sync_receipt_directory(&pending)?;
                Ok(None)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    } else {
        // PostToolUse cannot claim another call's result, including an unrelated
        // tool/session or a blocked duplicate with a different invocation ID.
        if read_receipt(&pending).ok().as_deref() != Some(key.as_str()) {
            return Ok(None);
        }
        let response = payload
            .get("tool_response")
            .or_else(|| payload.get("toolResponse"));
        if response.is_some_and(|response| successful_result(response, 0)) {
            // Publish only a complete, synced confirmation. A previously torn
            // receipt must be repairable by a later correlated successful call.
            // Concurrent successful owners can safely replace one another.
            publish_receipt(dir, &confirmed, &owner)?;
        }
        Ok(None)
    }
}

fn publish_receipt(dir: &Path, receipt: &Path, owner: &str) -> Result<(), String> {
    let temporary = dir.join(format!(
        ".confirmation-{}-{:016x}.tmp",
        std::process::id(),
        rand::random::<u64>()
    ));
    let mut file = create_receipt(&temporary).map_err(|error| error.to_string())?;
    let result = file
        .write_all(owner.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temporary, receipt))
        .map_err(|error| error.to_string())
        .and_then(|()| sync_receipt_directory(receipt));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn valid_owner(owner: &str) -> bool {
    owner.len() == 64 && owner.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn create_receipt(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn read_receipt(path: &Path) -> std::io::Result<String> {
    let mut result = String::new();
    crate::services::tui_input::provider_io::ReadMode::Receipt
        .open(path)?
        .take(65)
        .read_to_string(&mut result)?;
    Ok(result)
}

/// On Unix, flushes the directory holding `entry` and that directory's parent;
/// elsewhere nothing is flushed.
fn sync_receipt_directory(entry: &Path) -> Result<(), String> {
    #[cfg(unix)]
    for child in std::iter::once(entry).chain(entry.parent()) {
        crate::domain::file_sync::fsync_parent_dir(child).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn successful_result(value: &Value, depth: u8) -> bool {
    if depth > 4 {
        return false;
    }
    match value {
        Value::Object(map) => {
            if map.get("isError") == Some(&Value::Bool(true))
                || map.get("success") == Some(&Value::Bool(false))
                || map.get("error").is_some_and(|v| !v.is_null())
            {
                return false;
            }
            if let Some(result) = map.get("result") {
                return successful_result(result, depth + 1);
            }
            // A JSON-RPC request/response ID is not a stored fragment ID.
            if map.contains_key("jsonrpc") {
                return false;
            }
            if let Some(content) = map.get("content") {
                return successful_result(content, depth + 1);
            }
            map.get("success") == Some(&Value::Bool(true))
                || ["fragmentId", "fragment_id", "id"].iter().any(|key| {
                    map.get(*key).is_some_and(|v| {
                        v.as_u64().is_some_and(|id| id > 0)
                            || v.as_str().is_some_and(|id| !id.trim().is_empty())
                    })
                })
        }
        Value::Array(blocks) => {
            !blocks.is_empty()
                && blocks.iter().all(|block| {
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .is_some_and(|v| successful_result(&v, depth + 1))
                })
        }
        Value::String(text) => serde_json::from_str::<Value>(text)
            .ok()
            .is_some_and(|v| successful_result(&v, depth + 1)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(id: &str, content: &str) -> Value {
        json!({"tool_name":"mcp__memento__remember", "tool_use_id":id, "tool_input":{"content":content,"topic":"family","type":"fact","workspace":"family"}})
    }
    fn run(dir: &Path, event: &str, payload: &Value) -> Option<String> {
        observe_at(
            ReceiptStore {
                dir,
                endpoint: "http://memento.test/mcp",
                identity: "test-identity",
            },
            "codex",
            event,
            "session",
            payload,
        )
    }

    #[test]
    fn confirmed_duplicate_is_denied_but_new_fact_metadata_scope_and_amend_pass() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = payload("one", "Family meal is at 18:00.");
        assert!(run(dir.path(), "PreToolUse", &first).is_none());
        first["tool_response"] =
            json!({"content":[{"type":"text", "text":"{\"success\":true,\"id\":31}"}]});
        assert!(run(dir.path(), "PostToolUse", &first).is_none());
        let mut retry = payload("two", "Family meal is at 18:00.");
        assert!(
            run(dir.path(), "PreToolUse", &retry)
                .unwrap()
                .contains("already stored successfully")
        );
        retry["tool_input"]["content"] = json!("Family meal is at 19:00.");
        assert!(run(dir.path(), "PreToolUse", &retry).is_none());
        retry["tool_input"]["assertionStatus"] = json!("confirmed");
        assert!(run(dir.path(), "PreToolUse", &retry).is_none());
        retry["tool_input"]["workspace"] = json!("another-family");
        assert!(run(dir.path(), "PreToolUse", &retry).is_none());
        retry["tool_name"] = json!("mcp__memento__amend");
        assert!(run(dir.path(), "PreToolUse", &retry).is_none());
    }

    #[test]
    fn mutations_invalidate_old_and_in_flight_confirmations_and_always_pass() {
        for tool in [
            "mcp__memento__amend",
            "mcp__memento__forget",
            "mcp__memento__memory_consolidate",
            "mcp__memento__session_rotate",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut first = payload("first", "Family meal is at 18:00.");
            run(dir.path(), "PreToolUse", &first);
            first["tool_response"] = json!({"success":true});
            run(dir.path(), "PostToolUse", &first);
            assert!(
                run(
                    dir.path(),
                    "PreToolUse",
                    &payload("duplicate", "Family meal is at 18:00.")
                )
                .is_some()
            );
            // Mutation events need neither parsable args nor a success response:
            // they are never denied, and uncertainty must invalidate receipts.
            let mutation = json!({"tool_name":tool});
            assert!(run(dir.path(), "PreToolUse", &mutation).is_none());
            let mut during = payload("during-mutation", "Family meal is at 18:00.");
            assert!(run(dir.path(), "PreToolUse", &during).is_none());
            during["tool_response"] = json!({"success":true});
            run(dir.path(), "PostToolUse", &during);
            assert!(run(dir.path(), "PostToolUse", &mutation).is_none());
            // A delayed old completion cannot make a newer generation stale.
            run(dir.path(), "PostToolUse", &first);
            assert!(
                run(
                    dir.path(),
                    "PreToolUse",
                    &payload("after-mutation", "Family meal is at 18:00.")
                )
                .is_none()
            );
        }
    }

    #[test]
    fn uncertain_results_and_unrelated_posts_never_claim_success_or_block_new_facts() {
        let dir = tempfile::tempdir().unwrap();
        let first = payload("one", "New fact");
        assert!(run(dir.path(), "PreToolUse", &first).is_none());
        let mut other = payload("two", "New fact");
        other["tool_response"] = json!({"success":true});
        run(dir.path(), "PostToolUse", &other);
        assert!(run(dir.path(), "PreToolUse", &other).is_none());
        other["tool_use_id"] = json!("one");
        other["tool_response"] = json!({"isError":true,"success":true});
        run(dir.path(), "PostToolUse", &other);
        assert!(run(dir.path(), "PreToolUse", &other).is_none());
        other["tool_response"] = json!({"success":true});
        observe_at(
            ReceiptStore {
                dir: dir.path(),
                endpoint: "http://memento.test/mcp",
                identity: "test-identity",
            },
            "codex",
            "PostToolUse",
            "other-session",
            &other,
        );
        assert!(run(dir.path(), "PreToolUse", &other).is_none());
    }
}
