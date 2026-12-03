use super::*;

#[test]
fn six_requeues_and_restarts_render_one_wip_with_exact_raw_bytes() {
    let raw = "quoted bytes\r\n[WIP 리마인더] typed by the user\n";
    let warning = "dirty worktree";
    let expected = format!(
        "{}\n\n{raw}",
        crate::services::discord::router::response_format::format_turn_end_wip_warning_injection(
            warning
        )
        .unwrap()
    );
    let mut context = RetryPromptContext::raw(Some(raw.into()));
    let mut reply = None;
    for attempt in 0..7 {
        context.selected.wip = Some(warning.into());
        reply = render(&context);
        if attempt < 6 {
            context = RetryPromptContext::restore(context.requeue());
        }
    }
    assert_eq!(
        reply.as_deref(),
        Some(expected.as_str()),
        "WIP_REPEAT_BYTE_CONTRACT"
    );
}

