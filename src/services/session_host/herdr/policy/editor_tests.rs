use super::*;

#[test]
fn editor_refuses_invalid_duplicate_and_non_boolean_policy() {
    for raw in [
        "[session]\nresume_agents_on_restore=true\nresume_agents_on_restore=false\n",
        "[session",
        "[session]\nresume_agents_on_restore='true'\n",
        "[session]\nresume_agents_on_restore=1\n",
        "session = false\n",
    ] {
        assert!(
            candidate(raw).is_err(),
            "invalid_policy_refusal_contract: {raw}"
        );
    }
}

#[test]
fn writer_replay_preserves_false_across_theme_sound_toast_and_onboarding() {
    let mut current = "[session]\r\nresume_agents_on_restore=false\r\n".to_owned();
    for (section, key, value) in [
        ("theme", "name", "\"dark\""),
        ("theme", "auto_switch", "false"),
        ("ui.sound", "enabled", "true"),
        ("ui.toast", "delivery", "\"herdr\""),
        ("session", "resume_agents_on_restore", "false"),
    ] {
        current = writer_compat::upsert(&current, section, key, value);
        assert!(
            is_false(&current),
            "current_text_writer_preserves_false_contract"
        );
    }
    let onboarding = writer_compat::top_bool(&current, "onboarding", false);
    assert!(
        is_false(&onboarding),
        "onboarding_reads_current_text_contract"
    );
    assert_eq!(writer_compat::verify(&current), Ok(()));
}

#[test]
fn semantic_false_recognizes_inline_dotted_and_quoted_paths_without_editing_them() {
    for raw in [
        "session={resume_agents_on_restore=false}",
        "session.resume_agents_on_restore=false",
        "['session']\n'resume_agents_on_restore'=false",
    ] {
        assert!(is_false(raw), "semantic_false_inline_item_contract: {raw}");
        assert_eq!(
            candidate(raw),
            Err(EditError::WriterIncompatible),
            "writer_replay_is_required_even_for_false_contract"
        );
    }
}
