use super::*;

#[test]
fn retired_status_panel_edits_omit_footer_for_both_providers() {
    for provider in [
        crate::services::provider::ProviderKind::Claude,
        crate::services::provider::ProviderKind::Codex,
    ] {
        let status = "⠸ 계속 처리 중\n턴 시작 : <t:1700000000:R>";
        let body = "본문\n\n```rust\nfn main() {}\n```";
        let current = build_status_panel_streaming_edit_text(body, status, &provider);
        assert_eq!(
            current,
            build_status_panel_streaming_edit_text(body, "", &provider),
            "the status block only reserves budget"
        );
        assert!(!current.contains("계속 처리 중"));
        assert_eq!(
            build_status_panel_streaming_edit_text("", status, &provider),
            "⠋ 계속 처리 중"
        );
    }
}
