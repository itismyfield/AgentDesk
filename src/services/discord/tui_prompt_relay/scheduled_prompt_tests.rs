//! Rows and hook payloads are the ones Claude Code 2.1.325 wrote for a real one-shot `CronCreate`
//! fire (2026-11-14, session 708eaac7), with only the prompt id and transcript path replaced.

use super::*;
use crate::services::tui_prompt_dedupe::{
    extract_prompt_from_hook_payload, extract_prompt_id_from_hook_payload,
};

const REAL_PROMPT_ID: &str = "3fc992ba-8e68-43c2-a178-6ed88df586d3";
const HOOK_PAYLOAD: &str = r#"{"session_id":"708eaac7-d46f-4c29-837a-84e79c2d811f","transcript_path":"TRANSCRIPT","cwd":"/tmp/i8142-probe2/proj","prompt_id":"3fc992ba-8e68-43c2-a178-6ed88df586d3","permission_mode":"auto","hook_event_name":"UserPromptSubmit","prompt":"i8142 probe line one\nsecond line with `backticks`"}"#;
const ENQUEUE_ROW: &str = r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-11-13T23:24:00.328Z","sessionId":"708eaac7-d46f-4c29-837a-84e79c2d811f","content":"i8142 probe line one\nsecond line with `backticks`"}"#;
const DEQUEUE_ROW: &str = r#"{"type":"queue-operation","operation":"dequeue","timestamp":"2026-11-13T23:24:00.335Z","sessionId":"708eaac7-d46f-4c29-837a-84e79c2d811f"}"#;
const FIRE_ROW: &str = r#"{"parentUuid":"d56236d0-3c8f-41dc-8ec7-580cbb1f0d3b","isSidechain":false,"type":"system","subtype":"scheduled_task_fire","content":"Running scheduled task (Nov 14 8:24am)","isMeta":false,"timestamp":"2026-11-13T23:24:00.327Z","uuid":"8156566a-f661-406c-adff-025cfdde0230","taskId":"abbf09df","cron":"24 8 14 11 *","prompt":"i8142 probe line one second line with `backticks`","userType":"external","entrypoint":"sdk-cli","cwd":"/tmp/i8142-probe2/proj","sessionId":"708eaac7-d46f-4c29-837a-84e79c2d811f","version":"2.1.325","gitBranch":"HEAD"}"#;
const SCHEDULED_USER_ROW: &str = r#"{"parentUuid":"8156566a-f661-406c-adff-025cfdde0230","isSidechain":false,"promptId":"3fc992ba-8e68-43c2-a178-6ed88df586d3","type":"user","message":{"role":"user","content":"i8142 probe line one\nsecond line with `backticks`"},"isMeta":true,"uuid":"e240fedf-dea7-4efe-a5ba-120d919918f7","timestamp":"2026-11-13T23:24:00.344Z","permissionMode":"auto","promptSource":"system","queueSkipSlashCommands":true,"wakeupSource":"schedule_wakeup","scheduledTaskId":"abbf09df","scheduledFireId":"8156566a-f661-406c-adff-025cfdde0230","turnOrigin":"scheduled","turnPosition":{"promptIndex":1,"turnIndex":2},"queuePriority":"later","queueSkipAttachments":true,"userType":"external","entrypoint":"sdk-cli","cwd":"/tmp/i8142-probe2/proj","sessionId":"708eaac7-d46f-4c29-837a-84e79c2d811f","version":"2.1.325","gitBranch":"HEAD"}"#;
/// The same session's typed input, as Claude wrote it (session 64c63eeb row 6), text swapped.
const TYPED_USER_ROW: &str = r#"{"parentUuid":null,"isSidechain":false,"promptId":"3fc992ba-8e68-43c2-a178-6ed88df586d3","type":"user","message":{"role":"user","content":"i8142 probe line one\nsecond line with `backticks`"},"uuid":"5657c950-53bd-480f-9907-74dcd4001c17","timestamp":"2026-11-13T23:17:21.096Z","permissionMode":"auto","origin":{"kind":"human"},"promptSource":"typed","turnOrigin":"human","turnPosition":{"promptIndex":1,"turnIndex":1},"userType":"external","entrypoint":"sdk-cli","cwd":"/tmp/i8142-probe/proj","sessionId":"64c63eeb-8075-4df5-906a-679028ef264d","version":"2.1.325","gitBranch":"HEAD"}"#;

const SCHEDULED_NOTICE: &str =
    "-# ⏰ scheduled prompt\n```\ni8142 probe line one\nsecond line with `backticks`\n```";
const TYPED_NOTICE: &str =
    "-# ⌨️ tui direct input\n```\ni8142 probe line one\nsecond line with `backticks`\n```";

/// One hook submission against its own transcript file, through the hook observer's own calls.
struct Fire {
    _dir: tempfile::TempDir,
    transcript: PathBuf,
    prompt_id: String,
    observed: ObservedTuiPrompt,
}

impl Fire {
    fn submitted(case: &str) -> Self {
        let dir = tempfile::tempdir().expect("transcript dir");
        let transcript = dir
            .path()
            .join("708eaac7-d46f-4c29-837a-84e79c2d811f.jsonl");
        let prompt_id = format!("i8142-{case}");
        let mut payload: Value =
            serde_json::from_str(&HOOK_PAYLOAD.replace(REAL_PROMPT_ID, &prompt_id))
                .expect("hook payload");
        // Set as a JSON value: a Windows path's backslashes are no valid escapes inside a literal.
        payload["transcript_path"] = Value::from(transcript.to_str().expect("utf-8 path"));
        let hook_prompt_id = extract_prompt_id_from_hook_payload(&payload);
        assert_eq!(hook_prompt_id.as_deref(), Some(prompt_id.as_str()));
        note_hook_transcript("claude", hook_prompt_id.as_deref(), &payload);
        let observed = ObservedTuiPrompt {
            hosted_source: None,
            provider: "claude".to_string(),
            tmux_session_name: format!("AgentDesk-claude-i8142-{case}"),
            prompt: extract_prompt_from_hook_payload(&payload).expect("hook prompt"),
            source_event_id: None,
            observed_at: chrono::Utc::now(),
            external_input_lease_generation:
                crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
            ssh_direct_observation_generation:
                crate::services::tui_prompt_dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
            hook_prompt_id,
            row_prompt_id: None,
            native_turn_id: None,
            steer_echo: false,
        };
        Self {
            _dir: dir,
            transcript,
            prompt_id,
            observed,
        }
    }

    fn row(&self, row: &str) -> String {
        row.replace(REAL_PROMPT_ID, &self.prompt_id)
    }

    fn write(&self, rows: &[&str]) {
        append(
            &self.transcript,
            &rows.iter().map(|row| self.row(row)).collect::<Vec<_>>(),
        );
    }
}

fn append(path: &Path, rows: &[String]) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open transcript");
    for row in rows {
        writeln!(file, "{row}").expect("append row");
    }
}

#[tokio::test]
async fn scheduled_fire_notice_carries_the_scheduled_header() {
    let unmarked = r#"{"parentUuid":null,"isSidechain":false,"promptId":"3fc992ba-8e68-43c2-a178-6ed88df586d3","type":"user","message":{"role":"user","content":"i8142 probe line one\nsecond line with `backticks`"},"uuid":"e240fedf-dea7-4efe-a5ba-120d919918f7","timestamp":"2026-11-13T23:24:00.344Z"}"#;
    for (name, rows, notice) in [
        (
            "fire",
            &[ENQUEUE_ROW, DEQUEUE_ROW, FIRE_ROW, SCHEDULED_USER_ROW][..],
            SCHEDULED_NOTICE,
        ),
        ("typed", &[TYPED_USER_ROW][..], TYPED_NOTICE),
        (
            "old",
            &[ENQUEUE_ROW, DEQUEUE_ROW, unmarked][..],
            TYPED_NOTICE,
        ),
    ] {
        let fire = Fire::submitted(name);
        fire.write(rows);

        if name == "fire" {
            assert!(is_scheduled_fire(&fire.observed).await);
        }
        assert_eq!(direct_prompt_notice(&fire.observed).await, notice, "{name}");
    }
}

#[tokio::test]
async fn scheduled_row_that_lands_after_the_hook_is_waited_for() {
    let fire = Fire::submitted("late");
    // Nothing of the fire is flushed when the hook fires: queue rows land inside the grace,
    // the `user` row after it.
    let (path, queue_rows, fire_rows) = (
        fire.transcript.clone(),
        vec![
            fire.row(ENQUEUE_ROW),
            fire.row(DEQUEUE_ROW),
            fire.row(FIRE_ROW),
        ],
        vec![fire.row(SCHEDULED_USER_ROW)],
    );
    let writer = tokio::spawn(async move {
        tokio::time::sleep(ROW_WAIT_STEP * 2).await;
        append(&path, &queue_rows);
        tokio::time::sleep(ROW_WAIT_STEP * QUEUE_WAIT_STEPS as u32).await;
        append(&path, &fire_rows);
    });

    assert_eq!(direct_prompt_notice(&fire.observed).await, SCHEDULED_NOTICE);
    writer.await.expect("late writer");
}

#[tokio::test]
async fn input_queued_under_a_running_scheduled_prompt_id_is_not_scheduled() {
    // A person's input queued during the scheduled turn may be submitted under that turn's id.
    let mut fire = Fire::submitted("shared");
    fire.write(&[ENQUEUE_ROW, DEQUEUE_ROW, FIRE_ROW, SCHEDULED_USER_ROW]);
    fire.observed.prompt = "stop that and report".to_string();
    let typed = TYPED_USER_ROW.replace(
        r#"i8142 probe line one\nsecond line with `backticks`"#,
        "stop that and report",
    );
    fire.write(&[typed.as_str()]);

    assert_eq!(
        direct_prompt_notice(&fire.observed).await,
        "-# ⌨️ tui direct input\n```\nstop that and report\n```"
    );
}
