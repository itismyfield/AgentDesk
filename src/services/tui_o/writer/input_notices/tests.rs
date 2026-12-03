use super::*;
use serde_json::json;
use std::path::PathBuf;

use crate::services::tui_o::shadow::SourceRange;

#[path = "history_tests.rs"]
mod history_tests;

fn record(uuid: &str, text: &str) -> CapturedRecord {
    let line = serde_json::to_vec(&json!({"type":"user", "uuid":uuid,
        "promptId":"shared-hook-id", "message":{"role":"user","content":text}}))
    .unwrap();
    CapturedRecord {
        start: 10,
        end: 11 + line.len() as u64,
        line,
    }
}

fn origin(record: &CapturedRecord) -> NoticeOrigin {
    NoticeOrigin {
        record: SourceRange {
            source: crate::services::tui_o::shadow::SourceId {
                session_id: "native-session".into(),
                path: PathBuf::from("/fixture/input.jsonl"),
                dev: 1,
                ino: 2,
            },
            start: record.start,
            end: record.end,
        },
        logical_session: "notice-test-pane".into(),
        binding_seq: 3,
        execution_nonce: "execution".into(),
    }
}

fn project(projection: &mut Projection, row: &CapturedRecord) -> Result<Option<PieceWork>, String> {
    projection.project(7332, ShadowProvider::Claude, row, Ok(origin(row)))
}

#[test]
fn queued_prompt_blocks_render_like_the_same_user_input() {
    let text = |part| json!({"type": "text", "text": part});
    for content in [
        json!("one\ntwo"),
        json!([text("one\ntwo")]),
        json!([text("one"), text("two")]),
        json!([text("one"), {"type": "image"}, text("two")]),
    ] {
        let user = native_input(&json!({"type":"user", "uuid":"input",
            "message":{"content":content}}))
        .unwrap();
        let command = native_input(&json!({"type":"attachment", "uuid":"physical",
            "attachment":{"type":"queued_command", "commandMode":"prompt",
                "origin":{"kind":"human"}, "source_uuid":"input", "prompt":content}}))
        .unwrap();
        assert_eq!(command.prompt, user.prompt);
        assert_eq!(command.uuid, user.uuid);
        assert_eq!(command.command_row_uuid.as_deref(), Some("physical"));
    }
}

/// The row Claude Code 2.1.325 wrote for a real one-shot `CronCreate` fire (session 708eaac7).
const SCHEDULED_USER_ROW: &str = r#"{"parentUuid":"8156566a-f661-406c-adff-025cfdde0230","isSidechain":false,"promptId":"3fc992ba-8e68-43c2-a178-6ed88df586d3","type":"user","message":{"role":"user","content":"i8142 probe line one\nsecond line with `backticks`"},"isMeta":true,"uuid":"e240fedf-dea7-4efe-a5ba-120d919918f7","timestamp":"2026-11-13T23:24:00.344Z","permissionMode":"auto","promptSource":"system","queueSkipSlashCommands":true,"wakeupSource":"schedule_wakeup","scheduledTaskId":"abbf09df","scheduledFireId":"8156566a-f661-406c-adff-025cfdde0230","turnOrigin":"scheduled","turnPosition":{"promptIndex":1,"turnIndex":2},"queuePriority":"later","queueSkipAttachments":true,"userType":"external","entrypoint":"sdk-cli","cwd":"/tmp/i8142-probe2/proj","sessionId":"708eaac7-d46f-4c29-837a-84e79c2d811f","version":"2.1.325","gitBranch":"HEAD"}"#;

fn captured(row: &str) -> CapturedRecord {
    CapturedRecord {
        start: 10,
        end: 11 + row.len() as u64,
        line: row.as_bytes().to_vec(),
    }
}
