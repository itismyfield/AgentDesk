//! A Bound Codex Herdr pane's later prompts and its restart: each prompt is confirmed before one
//! write and a refused one writes nothing; a restart restores only the source its log names.

#[path = "provider_dispatch_codex_herdr_followup_tests/clear_execute_tests.rs"]
mod clear_execute_tests;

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

/// A compact composer holding `input`, under output whose rule and footer text pass readiness.
fn drafted(input: &str) -> String {
    let rule = "─".repeat(30);
    format!("earlier output\n{rule}\n  Ctrl+J newline   ⏎ send\n\n› {input}\n\n{STATUS}")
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

fn counts(published: usize, withheld: usize) -> ReconnectCounts {
    ReconnectCounts {
        channels: published + withheld,
        published,
        withheld,
        ..ReconnectCounts::default()
    }
}

fn binding(fx: &Fixture) -> Option<crate::services::tui_prompt_dedupe::TuiRuntimeBinding> {
    crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical())
}

// T2-2: text in the compact composer, even one readiness passes, or any boxed composer, refuses
// the follow-up with nothing written, held or unbound; a bare `›` then takes it.
#[test]
fn a_draft_in_the_bound_composer_refuses_the_follow_up_and_is_left_as_it_is_pg() {
    let fx = Fixture::admitted("strict-draft");
    let launcher = Arc::new(Launcher::default());
    let (nonce, path) = launch(&fx, &fx.ports(&launcher));
    let edge = "─".repeat(30);
    let footer = "  Esc to interrupt   Ctrl+J newline   ⏎ send";
    let drafts = [
        "남은 초안",
        "message▌",
        "MESSAGE▌",
        "send▌a message",
        "Send▌a message",
        "▌send a message",
        "▌Send a message…",
        "▌",
        "Send a message▌",
        "Explain Ctrl+J newline",
    ];
    let boxed = [
        "│ 남은 초안▌                   │",
        "│ ▌남은 초안                   │",
        "│ 남은 초안                    │\n│ ▌                            │",
        "│ message▌                     │",
        "│ MESSAGE▌                     │",
        "│ send▌a message               │",
        "│ ▌send a message!             │",
        "│ Send a message▌              │",
        "│ Send a message               │\n│ ▌                            │",
        "│ 남은 초안                    │\n│ ──────────────────────────── │\n│ ▌                            │",
        "│                              │",
        "│ ▌Send a message…             │",
        "│ ▌                            │",
    ];
    let mut unread: Vec<String> = boxed.iter().map(|body| composer(body)).collect();
    unread.extend([
        composer(&format!(
            "│ 남은 초안                    │\n╰{edge}╯\n╭{edge}╮\n│ ▌                            │"
        )),
        format!("╭{edge}\n│ ▌                            │\n╰{edge}╯\n{footer}\n{STATUS}"),
        format!("╭{edge}╮\n│ ▌                            │\n╰{edge}\n{footer}\n{STATUS}"),
    ]);
    let refused = drafts.iter().map(|input| (drafted(input), "ComposerDraft"));
    let unread = unread.into_iter().map(|s| (s, "ComposerUnread"));
    refused_untouched(&fx, &launcher, &nonce, refused.chain(unread).collect());
    fx.rig.answer("pane.read", screen(READY));
    let (taken, messages) = fx.turn(&fx.record(), &fx.ports(&launcher), || {
        reply(&fx, &path, 4, "t2", "t2")
    });
    assert_eq!(taken, Ok(()));
    assert_eq!(texts(&messages), ["t2"]);
}

/// Each follow-up on its screen writes, holds and unbinds nothing; the refusal reasons are checked
/// after every screen's effects, so a refusal for another reason cannot hide a later write.
fn refused_untouched(
    fx: &Fixture,
    launcher: &Arc<Launcher>,
    nonce: &str,
    cases: Vec<(String, &str)>,
) {
    let mut reasons = Vec::new();
    for (screen_text, why) in cases {
        fx.rig.answer("pane.read", screen(&screen_text));
        let (second, _) = fx.turn(&fx.record(), &fx.ports(launcher), || {});
        assert_eq!(
            fx.rig.sends(),
            prompt_sends(),
            "no write and no key: {screen_text}"
        );
        assert!(!hold_of(nonce).exists(), "{screen_text}");
        assert_eq!(fx.row(), Some(HostedState::Bound), "{screen_text}");
        reasons.push((screen_text, why, second));
    }
    for (screen_text, why, second) in reasons {
        let second = second.unwrap_err();
        assert!(second.contains(why), "{screen_text}: {second}");
    }
}

// An Enter whose reply never came may have submitted the follow-up: its hold stays and nothing is
// sent again.
#[test]
fn an_unanswered_follow_up_enter_keeps_the_hold_and_sends_nothing_again_pg() {
    let fx = Fixture::admitted("unclear-enter");
    let launcher = Arc::new(Launcher::default());
    let (nonce, _) = launch(&fx, &fx.ports(&launcher));
    fx.rig.answer_sends_then_leave_unanswered(1);
    let (second, _) = fx.turn(&fx.record(), &fx.ports(&launcher), || {});
    assert!(second.is_err());
    held_after(
        &fx,
        &launcher,
        &nonce,
        [prompt_sends(), prompt_sends()].concat(),
    );
}

/// A follow-up that left exactly `sent` keeps its hold, and the next prompt writes nothing.
fn held_after(fx: &Fixture, launcher: &Arc<Launcher>, nonce: &str, sent: Vec<Value>) {
    assert_eq!(fx.rig.sends(), sent);
    assert!(hold_of(nonce).exists());
    fx.rig.leave_sends_unanswered(false);
    let (third, _) = fx.turn(&fx.record(), &fx.ports(launcher), || {});
    assert!(third.unwrap_err().contains("input held"));
    assert_eq!(fx.rig.sends(), sent);
}

/// A bound pane whose log `change` leaves without its logged source restores nothing on restart,
/// and its next prompt is refused with nothing written.
fn restart_restores_nothing(tag: &str, change: impl FnOnce(&Fixture, &Path)) {
    let _on = crate::services::turn_host::force_codex_switch_for_test(Some(true));
    let fx = Fixture::admitted(tag);
    let launcher = Arc::new(Launcher::default());
    let (_, path) = launch(&fx, &fx.ports(&launcher));
    change(&fx, &path);
    assert_eq!(
        restart_and_reconnect(&fx, &ProviderKind::Codex),
        counts(0, 1)
    );
    assert_eq!(binding(&fx), None);
    let (second, _) = fx.turn(&fx.record(), &fx.ports(&launcher), || {});
    assert!(second.unwrap_err().contains("NoSource"));
    assert_eq!(fx.rig.sends(), prompt_sends());
}

// A rollout file replaced since its hook logged it is not the logged source.
#[test]
fn a_restart_restores_no_codex_rollout_replaced_since_it_was_logged_pg() {
    use std::os::unix::fs::MetadataExt;
    restart_restores_nothing("replaced-rollout", |_, path| {
        // Moved aside, not removed: a freed inode could be handed to the new file.
        let aside = path.with_extension("replaced");
        std::fs::rename(path, &aside).unwrap();
        std::fs::write(path, std::fs::read(&aside).unwrap()).unwrap();
        let (old, new) = (
            std::fs::metadata(&aside).unwrap(),
            std::fs::metadata(path).unwrap(),
        );
        assert_ne!(
            (old.dev(), old.ino()),
            (new.dev(), new.ino()),
            "a new rollout file"
        );
    });
}

// T2-8: O posts what a turn wrote before a restart once, and after the restart and the pane's
// restore only what was written since; nothing is posted again or lost.
#[test]
fn o_posts_only_the_rest_of_a_turn_across_a_restart_and_its_restore_pg() {
    let fx = Fixture::admitted("o-restart");
    let launcher = Arc::new(Launcher::default());
    let o = Mutex::new(None);
    let mut ports = fx.ports(&launcher);
    ports.o = Some(&o);
    let (_, path) = launch(&fx, &ports);
    let mut o = o.into_inner().unwrap().unwrap();
    let step = |o: &mut ODrive| {
        let _runtime = fx.rt.enter();
        fx.rt.block_on(o.step())
    };
    assert_eq!(step(&mut o), ["답"]);
    append(&path, &started_lines("t2", "앞"));
    assert_eq!(step(&mut o), ["답", "앞"]);
    let _on = crate::services::turn_host::force_codex_switch_for_test(Some(true));
    assert_eq!(
        restart_and_reconnect(&fx, &ProviderKind::Codex),
        counts(1, 0)
    );
    o.restart();
    append(&path, &turn_lines("t2", "뒤")[1..]);
    assert_eq!(step(&mut o), ["답", "앞", "뒤"]);
    assert_eq!(step(&mut o), ["답", "앞", "뒤"]);
}

#[path = "provider_dispatch_codex_herdr_activation_tests.rs"]
mod activation;

#[path = "provider_dispatch_codex_t14_composed_tests.rs"]
mod t14_composed;
