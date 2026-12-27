use super::*;
use crate::services::claude_tui::hook_server::adoption_retry::deferred_adoption_count;
use crate::services::session_host;

#[cfg(test)]
fn fence_envelope(
    tmux: &str,
    channel: u64,
) -> crate::services::tui_prompt_dedupe::binding_context::HookBindingEnvelope {
    use crate::services::tui_prompt_dedupe::binding_context::*;
    let prepared =
        PreparedIncarnation::prepare("claude", tmux, Some(channel), None, false).unwrap();
    let marker = session_host::session_temp_path(tmux, "spawn_nonce");
    fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    fs::write(marker, &prepared.context.execution_nonce).unwrap();
    HookBindingEnvelope {
        context: CapturedContext::Captured(prepared.context.into()),
        observed: Default::default(),
    }
}

#[cfg(test)]
fn fence_hook(
    ingress: &Ingress,
    command: &str,
    payload: &Value,
    envelope: &crate::services::tui_prompt_dedupe::binding_context::HookBindingEnvelope,
) -> u16 {
    ingress
        .send_envelope(
            &format!("/hooks/claude/SessionStart?session_id={command}"),
            payload,
            Some(&uuid()),
            Some(&envelope.encode().unwrap()),
        )
        .0
}

#[test]
fn native_fence_refuses_old_nonce_and_missing_marker_without_side_effects() {
    let (_root, _env) = crate::services::tui_prompt_dedupe::binding_context::tests::fixture();
    let ingress = Ingress::new();
    let (tmux, channel, a, b) = (format!("fence-{}", uuid()), 657_701, uuid(), uuid());
    ingress.pane(&tmux, channel, &a);
    let envelope = fence_envelope(&tmux, channel);
    ingress.transcript(&b);
    let original = binding_events_since(channel, 0).unwrap();
    let mut rx = ingress.state.subscribe();
    let marker = session_host::session_temp_path(&tmux, "spawn_nonce");
    for nonce in [None, Some(uuid::Uuid::new_v4().simple().to_string())] {
        if let Some(nonce) = nonce {
            fs::write(&marker, nonce).unwrap();
        } else {
            fs::remove_file(&marker).unwrap();
        }
        assert_eq!(
            fence_hook(&ingress, &a, &ingress.payload(&b, Some("clear")), &envelope),
            425
        );
        assert_eq!(binding_events_since(channel, 0).unwrap(), original);
        assert_eq!(
            runtime_binding_for_tmux_session(&tmux)
                .unwrap()
                .session_id
                .as_deref(),
            Some(a.as_str())
        );
        assert_eq!(deferred_adoption_count(), 0);
        assert_eq!(drain(&mut rx), 0);
    }
}
