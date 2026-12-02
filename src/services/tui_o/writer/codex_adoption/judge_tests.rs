use super::judge::{Verdict, judge};

use super::{Evidence, Provider, RuntimeKind};

#[test]
fn either_provider_or_runtime_can_exclude_claude_from_codex_adoption() {
    for (provider, runtime_kind) in [
        (Provider::Claude, RuntimeKind::CodexTui),
        (Provider::Codex, RuntimeKind::ClaudeTui),
    ] {
        let evidence = Evidence {
            provider,
            runtime_kind,
            ..Evidence::default()
        };
        assert_eq!(judge(&evidence).boundary, Verdict::OutOfScope);
    }
}

use super::Wrapper;

#[test]
fn wrapper_cursor_survives_deserialization() {
    let wrapper: Wrapper = serde_json::from_str(r#"{"cursor":900}"#).unwrap();
    assert_eq!(wrapper.present().unwrap().cursor, Some(900));
}
