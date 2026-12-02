use super::*;
use crate::services::tui_o::shadow::tap::TuiOConfig;
use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission;
#[path = "turn_summary_actor_tests.rs"]
mod summaries;

fn native(value: serde_json::Value) -> Vec<u8> {
    format!("{value}\n").into_bytes()
}

fn native_records(provider: ShadowProvider) -> (Vec<Vec<u8>>, &'static str) {
    match provider {
        ShadowProvider::Claude => (
            vec![
                native(serde_json::json!({
                    "type":"assistant", "uuid":"uuid-tool", "apiBlockIndex":0,
                    "cwd":"/work/project", "message":{"id":"m-tool", "content":[{
                        "type":"tool_use", "id":"tool-call", "name":"Bash",
                        "input":{"command":"cargo check"},
                    }]},
                })),
                native(serde_json::json!({
                    "type":"user", "uuid":"uuid-result", "message":{"content":[{
                        "type":"tool_result", "tool_use_id":"tool-call",
                        "is_error":false, "content":"PRIVATE_TOOL_RESULT",
                    }]},
                })),
                row("m-body", "answer"),
            ],
            "m-tool:0",
        ),
        ShadowProvider::Codex => (
            vec![
                native(serde_json::json!({"type":"event_msg", "payload":{
                    "type":"task_started", "turn_id":"turn-1",
                }})),
                native(serde_json::json!({"type":"response_item", "payload":{
                    "type":"function_call", "id":"fc-tool", "call_id":"tool-call",
                    "name":"functions.exec_command", "arguments":"{\"cmd\":\"cargo check\"}",
                }})),
                native(serde_json::json!({"type":"response_item", "payload":{
                    "type":"function_call_output", "call_id":"tool-call",
                    "output":"PRIVATE_TOOL_RESULT",
                }})),
                native(serde_json::json!({"type":"response_item", "payload":{
                    "type":"message", "role":"assistant", "id":"m-body",
                    "content":[{"type":"output_text", "text":"answer"}],
                }})),
                native(serde_json::json!({"type":"event_msg", "payload":{
                    "type":"task_complete", "turn_id":"turn-1",
                }})),
            ],
            "fc-tool",
        ),
        ShadowProvider::Antigravity => unreachable!("pane fixture"),
    }
}

