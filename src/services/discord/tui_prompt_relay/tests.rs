use super::injected_prompt_policy::{classify_injected_prompt, slash_command_control_kind};
use super::*;
use crate::services::discord::session_notice::observed_prompt_decision::is_local_only_slash_command_prompt;

fn compact_command_name_first_stub() -> &'static str {
    "<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args></command-args>"
}

// #3153: a MACHINE slash-command control echo must classify as
// SlashCommandControl — the raw `/loop …` ScheduleWakeup echo (HALF A of the
// double-post), the Claude Code expanded `<command-*>` wrapper (HALF B), the
// raw `/compact` echo (whole-token, incl. bare no-arg), and the
// `<local-command-stdout>Compacted` stdout line. #3178 (codex fix): a machine
// slash turn is now a FULL active turn (NOT suppressed) so concurrent input
// queues; it gets a kind-only anchor + ⏳ + synthetic inflight + ✅, and the
// near-simultaneous duplicate half is collapsed by the 2s dedupe gate.
#[test]
fn classify_injected_prompt_slash_command_control() {
    // HALF A — raw /loop echo.
    assert_eq!(
        classify_injected_prompt("/loop 5m /foo"),
        InjectedPromptClass::SlashCommandControl,
    );
    // HALF B — Claude Code expanded <command-*> wrapper.
    let wrapper = "<command-message>loop is running…</command-message>\
                       <command-name>/loop</command-name><command-args>5m /foo</command-args>";
    assert_eq!(
        classify_injected_prompt(wrapper),
        InjectedPromptClass::SlashCommandControl,
    );
    // Raw /compact echo with args.
    assert_eq!(
        classify_injected_prompt("/compact focus on the relay"),
        InjectedPromptClass::SlashCommandControl,
    );
    // Bare no-arg /compact (whole-token, EOS).
    assert_eq!(
        classify_injected_prompt("/compact"),
        InjectedPromptClass::SlashCommandControl,
    );
    // /compact command stdout line.
    assert_eq!(
        classify_injected_prompt("<local-command-stdout>Compacted (12.3k tokens)"),
        InjectedPromptClass::SlashCommandControl,
    );
    // /model command stdout line: local command output is a machine echo, not
    // a human TUI-direct prompt that should mint a synthetic turn.
    assert_eq!(
        classify_injected_prompt(
            "<local-command-stdout>Set model to Fable 5</local-command-stdout>"
        ),
        InjectedPromptClass::SlashCommandControl,
    );
    let command_name_first = compact_command_name_first_stub();
    assert_eq!(command_name_first.chars().count(), 134);
    assert_eq!(
        classify_injected_prompt(command_name_first),
        InjectedPromptClass::SlashCommandControl,
    );
    assert_eq!(slash_command_control_kind(command_name_first), "/compact");
    assert!(is_local_only_slash_command_prompt(command_name_first));

    // #3178 (codex fix): a machine slash turn is a FULL active turn — NOT
    // suppressed from the user-turn lifecycle (so concurrent input queues),
    // yet it is not a HUMAN active turn (no raw render), and it still delivers
    // assistant output via the bridge tail.
    let ctrl = InjectedPromptClass::SlashCommandControl;
    assert!(
        !ctrl.suppresses_user_turn_lifecycle(),
        "a machine slash turn must NOT suppress the active-turn lifecycle (it claims a full active turn so concurrent input queues)"
    );
    assert!(!ctrl.is_human_active_turn());
    assert!(ctrl.still_delivers_assistant_output());
}

fn local_control_prompt(tmux: &str, body: &str, entry_id: &str) -> ObservedTuiPrompt {
    ObservedTuiPrompt {
        hosted_source: None,
        provider: "claude".to_string(),
        tmux_session_name: tmux.to_string(),
        prompt: body.to_string(),
        source_event_id: Some(entry_id.to_string()),
        observed_at: chrono::Utc::now(),
        external_input_lease_generation:
            crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
        ssh_direct_observation_generation:
            crate::services::tui_prompt_dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
        hook_prompt_id: None,
        native_turn_id: None,
        steer_echo: false,
    }
}

#[test]
fn local_slash_control_note_path_dedupes_and_seals_dropped_half() {
    let sess = format!("local-control-note-path-{:p}", &0u8 as *const u8);
    let raw = local_control_prompt(&sess, "/compact", "compact-half-a");
    let envelope = local_control_prompt(&sess, compact_command_name_first_stub(), "compact-half-b");

    assert!(
        prepare_local_only_slash_control_note(&raw, "/compact").is_some(),
        "the first transcript half must render one Discord marker"
    );
    assert!(
        prepare_local_only_slash_control_note(&envelope, "/compact").is_none(),
        "the near-simultaneous envelope half must not render a second marker"
    );
    assert_eq!(
        crate::services::tui_prompt_dedupe::observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            &sess,
            compact_command_name_first_stub(),
            Some("compact-half-b"),
            chrono::Utc::now(),
        ),
        crate::services::tui_prompt_dedupe::PromptObservation::SuppressedReplayedEntry,
        "the dropped half must be sealed against watermark-reset replay"
    );

    let loop_prompt = local_control_prompt(&sess, "/loop", "loop-entry");
    assert!(
        prepare_local_only_slash_control_note(&loop_prompt, "/loop").is_some(),
        "different command kinds must remain independent"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn approved_control_note_on_wire_preserves_mentions_without_claiming_a_turn() {
    use crate::services::discord::admin_host_guard::tests::Recorder;
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let api = Recorder::start().await;
    let shared = super::super::make_shared_data_for_tests_with_storage(None);
    let channel = ChannelId::new(74_190_201);
    let logical = format!("p2-mentions-{}", uuid::Uuid::new_v4());
    let body = "/loop @everyone @here <@&5678> <@1234> inspect relay";
    let prompt = local_control_prompt(&logical, body, "p2-mentions-entry");
    let rendered = format_slash_command_control_note(&logical, "/loop", body);
    assert!(rendered.contains("@everyone @here ‹@&5678› ‹@1234›"));
    relay_observed_prompt(&shared, prompt.clone()).await;
    assert!(
        api.take().is_empty(),
        "an unowned observation cannot announce"
    );
    synthetic_start_wiring::post_suppressed_injection_note(
        &api.http,
        channel,
        &prompt,
        InjectedPromptClass::SlashCommandControl,
        Some("/loop"),
    )
    .await;
    let writes: Vec<_> = api
        .take()
        .into_iter()
        .filter(|call| !call.starts_with("GET "))
        .collect();
    let [post] = writes.as_slice() else {
        panic!("expected one approved note POST: {writes:?}");
    };
    let prefix = format!("POST /api/v10/channels/{}/messages ", channel.get());
    let posted: serde_json::Value =
        serde_json::from_str(post.strip_prefix(&prefix).unwrap()).unwrap();
    assert_eq!(posted["content"], rendered);
    assert_eq!(
        posted["allowed_mentions"]["parse"],
        serde_json::json!(["users"])
    );
    assert!(
        super::super::mailbox_snapshot(&shared, channel)
            .await
            .cancel_token
            .is_none()
    );
}

#[cfg(unix)]
mod codex_direct_owner_tests;

#[cfg(unix)]
#[test]
fn durable_channel_binding_wins_over_stale_rehydration_mirror() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let name = format!(
        "AgentDesk-claude-owner-binding-{}",
        uuid::Uuid::new_v4().simple()
    );
    crate::services::tui_prompt_dedupe::register_tmux_channel(&name, 456);
    assert_eq!(resolve_known_tmux_channel_id(&name), Some(456));

    crate::services::tmux_common::write_tmux_channel_binding(&name, 123).unwrap();
    assert_eq!(resolve_known_tmux_channel_id(&name), Some(123));

    let unknown = format!("{name}-unknown");
    assert_eq!(resolve_known_tmux_channel_id(&unknown), None);
}
