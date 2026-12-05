use super::*;
use serde_json::json;

#[test]
fn compact_summary_idle_transcript_scans_skip_summary_and_keep_human() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let summary = format!(
        "{}\n",
        json!({"type":"user","uuid":"summary",
        "isCompactSummary":true,"isVisibleInTranscriptOnly":true,
        "message":{"role":"user","content":"평범한 요약 문장"}})
    );
    let human = format!(
        "{}\n",
        json!({"type":"user","uuid":"human",
        "message":{"role":"user","content":"실제 사용자 입력"}})
    );
    for scan in [
        scan_claude_idle_transcript_for_prompt,
        scan_claude_idle_transcript_for_last_prompt,
    ] {
        std::fs::write(&path, &summary).unwrap();
        assert_eq!(
            scan(&path, 0).unwrap(),
            ClaudeIdleTranscriptScan::NoPrompt {
                offset: summary.len() as u64,
            }
        );
        std::fs::write(&path, format!("{summary}{human}{summary}")).unwrap();
        assert_eq!(
            scan(&path, 0).unwrap(),
            ClaudeIdleTranscriptScan::Prompt {
                prompt: "실제 사용자 입력".into(),
                prompt_start_offset: summary.len() as u64,
                line_end_offset: (summary.len() + human.len()) as u64,
                entry_id: Some("human".into()),
                prompt_id: None,
            }
        );
    }
}
