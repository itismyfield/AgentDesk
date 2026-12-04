//! A Bound Codex Herdr pane's later prompts and its restart: each prompt is confirmed before one
//! write and a refused one writes nothing; a restart restores only the source its log names.

use super::*;
use crate::services::discord::recovery_engine::herdr_reader::{
    ReconnectCounts, reconnect_counts, reconnect_restarted_herdr_with_shared,
};

/// A ready screen whose boxed composer holds the `body` lines, its status row below.
fn composer(body: &str) -> String {
    let edge = "─".repeat(30);
    format!(
        "earlier output\n╭{edge}╮\n{body}\n╰{edge}╯\n  Esc to interrupt   Ctrl+J newline   ⏎ send\n{STATUS}"
    )
}

/// A cold start answered and bound; its nonce and rollout.
fn launch(fx: &Fixture, ports: &Ports<'_>) -> (String, PathBuf) {
    let launched = Mutex::new(None);
    let (result, _) = fx.turn(&HostedRecord::Legacy, ports, || {
        if let Some(nonce) = fx.start_provider(&ports.launcher, true) {
            *launched.lock().unwrap() = fx.answer(&nonce).map(|(_, path)| (nonce, path));
        }
    });
    assert_eq!(result, Ok(()));
    assert_eq!(fx.row(), Some(HostedState::Bound));
    launched.into_inner().unwrap().unwrap()
}

/// What a dcserver restart forgets, then `provider`'s restart pass on this node's endpoint; the
/// fixture's hook ingress holds the dedupe test lock, so no other dedupe test sees the reset.
pub(super) fn restart_and_reconnect(fx: &Fixture, provider: &ProviderKind) -> ReconnectCounts {
    crate::services::tui_prompt_dedupe::reset_state_for_tests();
    crate::services::tui_prompt_dedupe::binding_events::forget_channel_for_tests(CHANNEL);
    reconnect(fx, provider)
}

/// One restart pass on this node's endpoint.
fn reconnect(fx: &Fixture, provider: &ProviderKind) -> ReconnectCounts {
    let _runtime = fx.rt.enter();
    let _registry = fx.rig.registry_on_this_thread();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[]);
    fx.rig.show_panes(&[PANE]);
    reconnect_restarted_herdr_with_shared(
        &crate::services::discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone())),
        provider,
    );
    reconnect_counts()
}

fn binding(fx: &Fixture) -> Option<crate::services::tui_prompt_dedupe::TuiRuntimeBinding> {
    crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical())
}

#[path = "provider_dispatch_codex_t14_composed_tests.rs"]
mod t14_composed;
