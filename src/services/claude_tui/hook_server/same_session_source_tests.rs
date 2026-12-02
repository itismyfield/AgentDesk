use super::*;
use crate::services::tui_prompt_dedupe::binding_context::{
    BINDING_HEADER, CapturedContext, HookBindingEnvelope, PreparedIncarnation,
};
use crate::services::tui_prompt_dedupe::binding_events::{claude_history, pinned_source};
use crate::services::tui_prompt_dedupe::{
    claude_session_rotation_for_tmux, register_launched_tmux_runtime_binding,
};

#[cfg(test)]
fn execution(ingress: &Ingress, channel: u64, session: &str) -> (String, HookBindingEnvelope) {
    let tmux = format!("source-{}", uuid());
    let prepared = PreparedIncarnation::prepare_at(
        "claude",
        &tmux,
        Some(channel),
        Some(session),
        false,
        ingress
            .dir
            .path()
            .parent()
            .map(std::path::Path::to_path_buf),
    )
    .unwrap();
    let marker = crate::services::tmux_common::session_temp_path(&tmux, "spawn_nonce");
    fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    fs::write(marker, &prepared.context.execution_nonce).unwrap();
    (
        tmux,
        HookBindingEnvelope {
            context: CapturedContext::Captured(prepared.context.into()),
            observed: Default::default(),
        },
    )
}

#[cfg(test)]
fn launch(ingress: &Ingress, tmux: &str, channel: u64, session: &str) -> TuiRuntimeBinding {
    let path = ingress.transcript(session);
    let mut binding = claude(&path, session);
    binding.last_offset = 17;
    register_provider_session("claude", session, tmux);
    register_tmux_channel(tmux, channel);
    register_launched_tmux_runtime_binding(tmux, binding.clone());
    assert!(pinned_source(channel, tmux).unwrap().is_none());
    binding
}

#[cfg(test)]
fn observe(session: &str, event: &str, payload: &Value, envelope: &HookBindingEnvelope) {
    let mut headers = HeaderMap::new();
    headers.insert(BINDING_HEADER, envelope.encode().unwrap().parse().unwrap());
    assert_eq!(
        observe_binding_hook(
            "claude",
            event,
            Some(session),
            Some(session),
            payload,
            &headers
        ),
        IngressOutcome::Proceed(ProceedReason::NoSessionSwitch)
    );
}

#[cfg(test)]
fn assert_pin(channel: u64, tmux: &str, envelope: &HookBindingEnvelope) {
    let CapturedContext::Captured(context) = &envelope.context else {
        panic!("the launch has a captured execution");
    };
    let (pin, history) = claude_history(channel, tmux, Some(&context.execution_nonce)).unwrap();
    let pin = pin.expect("an authentic hook verifies the registered source");
    assert!(history.complete);
    assert!(history.awaiting.is_none());
    assert_eq!(history.current.unwrap().pin.as_ref(), Some(&pin));
}

#[test]
fn concurrent_same_session_hooks_publish_one_pin() {
    let (_root, _env) = crate::services::tui_prompt_dedupe::binding_context::tests::fixture();
    let ingress = Ingress::new();
    let (channel, session) = (658_105, uuid());
    let (tmux, envelope) = execution(&ingress, channel, &session);
    let binding = launch(&ingress, &tmux, channel, &session);
    let before = events(channel).len();
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let (session, envelope, payload) = (
                session.clone(),
                envelope.clone(),
                ingress.payload(&session, None),
            );
            let root = ingress._root.path().to_path_buf();
            std::thread::spawn(move || {
                set_test_root(Some(&root));
                observe(&session, "UserPromptSubmit", &payload, &envelope);
                set_test_root(None);
            })
        })
        .collect();
    for worker in workers {
        crate::test_support::wait::join_within(worker, crate::test_support::wait::WAIT_CAP);
    }
    assert_pin(channel, &tmux, &envelope);
    assert_eq!(events(channel).len(), before + 1);
    assert_eq!(runtime_binding_for_tmux_session(&tmux), Some(binding));
}

