use crate::services::discord::placeholder_live_events::status_events::status_events_from_tool_use_with_id;
use crate::services::discord::placeholder_live_events::status_panel::StatusPanelState;
use crate::services::provider::ProviderKind;
use serde_json::{Value, json};

fn begin(state: &mut StatusPanelState, name: &str, input: Value, id: Option<&str>) {
    for event in status_events_from_tool_use_with_id(name, &input.to_string(), id) {
        state.apply(event);
    }
}
fn render(state: StatusPanelState) -> String {
    super::super::status_panel::render_status_panel(
        state,
        &ProviderKind::Claude,
        "턴 시작 : fixed\n마지막 업데이트 : fixed".to_string(),
        None,
    )
}

#[test]
fn activity_whole_panel_does_not_repeat_secret_descriptions_in_other_sections() {
    for name in ["Task", "Agent", "Bash", "exec_command", "WebSearch"] {
        let mut state = StatusPanelState::default();
        begin(
            &mut state,
            name,
            json!({"description":"check ghp_ShortFakeLeak9", "command":"echo --password 'FLAG_HEAD FLAG_TAIL'", "cmd":"curl https://SHORTUSER:SHORTPASS@example.test", "query":"api_key=SHORTQUERY"}),
            Some("s"),
        );
        let out = render(state).replace('\\', "").replace('\u{200b}', "");
        for forbidden in [
            "ghp_ShortFakeLeak9",
            "FLAG_HEAD",
            "FLAG_TAIL",
            "SHORTUSER",
            "SHORTPASS",
            "SHORTQUERY",
        ] {
            assert!(!out.contains(forbidden), "{name}: {forbidden}: {out}");
        }
    }
}
