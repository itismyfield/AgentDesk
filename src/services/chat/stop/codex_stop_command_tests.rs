use super::{Case, ProviderKind, user_stop, with_cases};
use crate::services::chat::stop::codex_stop_delivery_hook_test_support::AFTER_CODEX_PIN;
use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
use serde_json::json;
use std::io::Write;

fn on_escape(core: &FakeCore, case: &Case, events: &[(&str, &str)]) {
    let path = case.path.clone();
    let mut rows = Vec::new();
    for (kind, turn) in events {
        if *kind == "turn_aborted" {
            let marker = json!({"type":"response_item","payload":{"type":"message","role":"user",
                "content":[{"type":"input_text","text":"<turn_aborted>\nThe user interrupted the previous turn on purpose.\n</turn_aborted>"}],
                "internal_chat_message_metadata_passthrough":{"content_item_kinds":["generic.turn_aborted"]}}});
            writeln!(rows, "{marker}").unwrap();
        }
        let row = json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn,"reason":"interrupted"}});
        writeln!(rows, "{row}").unwrap();
    }
    core.world().sessions[0].report("working");
    core.world().on_key = Some(Box::new(move |pane, key| {
        if matches!(key, "esc" | "escape") {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            file.write_all(&rows).unwrap();
            pane.report("idle");
        }
    }));
}

#[test]
fn codex_user_stop_submits_one_command_even_after_a_second_press_or_lost_ack() {
    use crate::services::chat::actions::stop::run_slash_stop;
    for (kind, lost_ack) in [
        (HostKind::HerdrCore, false),
        (HostKind::HerdrCore, true),
        (HostKind::Rex, false),
    ] {
        with_cases(|case, runtime| {
            if case.provider != ProviderKind::Codex {
                return;
            }
            let (core, mut record) = (FakeCore::start(kind), case.record.clone());
            let pool = case.shared.pg_pool.as_ref().unwrap();
            let _hosts = runtime.block_on(core.take_over_stored(pool, &mut record, &[]));
            core.world().lose_reply = lost_ack;
            on_escape(&core, case, &[("turn_aborted", "turn-a")]);
            for _ in 0..2 {
                runtime.block_on(run_slash_stop(&case.shared, &case.provider, case.channel));
            }
            let world = core.world();
            let pane = &world.sessions[0];
            if kind == HostKind::HerdrCore {
                assert_eq!(pane.typed, ["/stop"]);
                assert_eq!(pane.keys, ["esc", "enter"]);
                assert!(world.calls.iter().any(|m| m == "terminal.interrupt"));
                assert!(!world.calls.iter().any(|m| m == "terminal.keys"));
            } else {
                assert_eq!(pane.keys, ["escape"]);
                assert!(pane.typed.is_empty());
            }
        });
    }
}

#[test]
fn same_turn_input_at_pin_allows_escape_and_the_confirmed_stop() {
    with_cases(|case, runtime| {
        if case.provider != ProviderKind::Codex {
            return;
        }
        let path = case.path.clone();
        *AFTER_CODEX_PIN.lock().unwrap() = Some(Box::new(move || {
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            let context = json!({"type":"turn_context","payload":{"turn_id":"turn-a"}});
            let input =
                json!({"type":"event_msg","payload":{"type":"user_message","turn_id":"turn-a"}});
            writeln!(file, "{context}\n{input}").unwrap();
        }));
        let core = &case.rig.core;
        on_escape(core, case, &[("turn_aborted", "turn-a")]);
        user_stop(case, runtime, "!stop");
        let world = core.world();
        assert_eq!(world.sessions[0].keys, ["esc", "enter"]);
        assert_eq!(world.sessions[0].typed, ["/stop"]);
    });
}

#[test]
fn server_cancel_and_unproven_or_superseded_codex_aborts_only_escape() {
    use crate::services::chat::stop::ChannelStop;
    let abort = ("turn_aborted", "turn-a");
    for (server, events) in [
        (true, vec![abort]),
        (false, vec![]),
        (false, vec![("task_complete", "turn-a")]),
        (false, vec![("turn_aborted", "turn-b")]),
        (false, vec![abort, ("user_message", "turn-a")]),
        (false, vec![abort, ("task_started", "turn-b")]),
    ] {
        with_cases(|case, runtime| {
            if case.provider != ProviderKind::Codex {
                return;
            }
            let core = &case.rig.core;
            on_escape(core, case, &events);
            if server {
                let stop =
                    ChannelStop::hosted_user_stop(&case.shared, &case.provider, case.channel, None);
                assert!(runtime.block_on(stop).is_some());
            } else {
                user_stop(case, runtime, "!stop");
            }
            let world = core.world();
            assert_eq!(world.sessions[0].keys, ["esc"], "{events:?}");
            assert!(world.sessions[0].typed.is_empty(), "{events:?}");
        });
    }
}
