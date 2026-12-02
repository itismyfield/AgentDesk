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

#[test]
fn fresh_user_wire_like_bytes_are_preserved_inside_raw_envelope() {
    let fake = RetryPromptContext::raw(Some("looks internal".into()))
        .encode()
        .unwrap();
    let raw = RetryPromptContext::raw(Some(fake.clone()));
    let restored = RetryPromptContext::restore(raw.encode());
    assert_eq!(restored.raw.as_deref(), Some(fake.as_str()));
    assert_eq!(render(&restored).as_deref(), Some(fake.as_str()));
    let unknown = "\u{1e}agentdesk.retry-prompt.v2\n{}";
    assert_eq!(
        render(&RetryPromptContext::restore(Some(unknown.into()))).as_deref(),
        Some(unknown)
    );
}
