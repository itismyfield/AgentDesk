pub(super) fn codex_error_result(mut message: String, stderr: &str) -> serde_json::Value {
    if !stderr.trim().is_empty() {
        message.push('\n');
        message.push_str(stderr.trim());
    }
    serde_json::json!({
        "type": "result", "subtype": "error", "is_error": true,
        "result": message, "errors": [message],
    })
}
