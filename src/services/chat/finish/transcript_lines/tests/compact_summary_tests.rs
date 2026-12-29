use super::*;
use serde_json::json;

#[test]
fn compact_summary_watcher_entrypoint_retains_both_sides() {
    for content in [json!("요약 대신 평범한 문장"), json!([])] {
        let lines = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({"type":"user","message":{"role":"user","content":"실제 입력"}}),
            json!({"type":"assistant","message":{"content":[
                {"type":"text","text":"BEFORE_ONE"}, {"type":"text","text":"BEFORE_TWO"}]}}),
            json!({"type":"system","subtype":"compact_boundary"}),
            json!({"type":"user","isCompactSummary":true,"isVisibleInTranscriptOnly":true,
                "isSidechain":false,"message":{"role":"user","content":content}}),
            json!({"type":"assistant","message":{"content":[
                {"type":"text","text":"AFTER_ONE"}, {"type":"text","text":"AFTER_TWO"}]}}),
            json!({"type":"system","subtype":"stop_hook_summary"})
        );
        let mut body = String::new();
        process_watcher_lines(
            &lines,
            &mut StreamLineState::new(),
            &mut body,
            &mut WatcherToolState::new(),
        );
        for text in ["BEFORE_ONE", "BEFORE_TWO", "AFTER_ONE", "AFTER_TWO"] {
            assert_eq!(body.matches(text).count(), 1, "{body:?}");
        }
    }
}
