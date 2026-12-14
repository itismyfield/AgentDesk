use agentdesk::router_test_support::intake_gate::format_attachment_reply_context;

#[test]
fn attachment_reply_context_keeps_canonical_message_id_and_all_files() {
    let attachments = (1..=5)
        .map(|index| {
            (
                format!("photo-{index}.png"),
                1024 * index,
                (index == 3).then_some("middle attachment".to_string()),
            )
        })
        .collect::<Vec<_>>();
    let context = format_attachment_reply_context("사용자", 1500, attachments).unwrap();
    assert!(context.starts_with("[Reply context — replied-to message]\nAuthor: 사용자\n"));
    assert!(context.ends_with("\n[End of reply context — the user's reply follows]"));
    assert!(context.contains("Canonical Discord message id: 1500"));
    assert!(context.contains("photo-1.png"));
    assert!(context.contains("photo-3.png"));
    assert!(context.contains("middle attachment"));
    assert!(context.contains("photo-5.png"));
}
