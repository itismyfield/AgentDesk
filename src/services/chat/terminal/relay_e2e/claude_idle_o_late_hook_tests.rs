use super::*;
use crate::services::claude_tui::hook_server::observation_ingress::{
    IngressOutcome, NotApplicableReason, observe_binding_hook,
};
use crate::services::session_host;
use crate::services::tui_o::store::rotation::SourceLink;

fn request(
    f: &Fixture,
    session: &str,
    event: &str,
    source: Option<&str>,
    published: bool,
) -> IngressOutcome {
    use crate::services::claude_tui::hook_server::relay_receipts::RELAY_PUBLISHED_AT_HEADER;
    use crate::services::tui_prompt_dedupe::binding_context::*;
    let nonce =
        std::fs::read_to_string(session_host::session_temp_path(&f.pane.tmux, "spawn_nonce"))
            .unwrap();
    let envelope = HookBindingEnvelope {
        context: CapturedContext::Captured(execution_context("claude", &nonce).unwrap().into()),
        observed: ObservedHookProcess::default(),
    };
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(BINDING_HEADER, envelope.encode().unwrap().parse().unwrap());
    if published {
        let at = chrono::Utc::now().to_rfc3339();
        headers.insert(RELAY_PUBLISHED_AT_HEADER, at.parse().unwrap());
    }
    let path = f.pane.path.with_file_name(format!("{session}.jsonl"));
    let payload = serde_json::json!({"session_id":session, "hook_event_name":event,
        "transcript_path":path, "source":source});
    observe_binding_hook(
        "claude",
        event,
        Some(&f.pane.a),
        Some(session),
        &payload,
        &headers,
    )
}

fn hook(f: &Fixture, cause: &str) {
    assert!(matches!(
        request(f, &f.pane.b, "SessionStart", Some(cause), false),
        IngressOutcome::Durable(_)
    ));
}

#[test]
fn terminal_clear_posts_the_first_reply_once_across_restart() {
    let first = &["A_BODY", "FIRST_REPLY"][..];
    let prior = &["A_BODY"][..];
    for (earlier, start, idle, prompt, expected) in [
        ("startup", "clear", true, true, first),
        ("clear", "clear", false, true, first),
        ("startup", "clear", true, false, prior),
        ("clear", "startup", true, true, prior),
    ] {
        run(async |f| {
            f.initialize(0);
            f.gate.acquired();
            let (a, b) = (&f.pane.a, &f.pane.b);
            let send = |session: &str, event: &str, source: Option<&str>| {
                request(&f, session, event, source, true)
            };
            assert!(matches!(
                send(a, "UserPromptSubmit", None),
                IngressOutcome::Proceed(_)
            ));
            let mut e = f.engine();
            e.capture().unwrap();
            e.deliver(20).await;
            let child = uuid::Uuid::new_v4().to_string();
            for (session, cause) in [(&child, earlier), (b, start)] {
                let path = f.pane.path.with_file_name(format!("{session}.jsonl"));
                let row = serde_json::json!({"type":"mode","sessionId":session});
                std::fs::write(path, format!("{row}\n")).unwrap();
                assert_eq!(
                    send(session, "SessionStart", Some(cause)),
                    IngressOutcome::NotApplicable(NotApplicableReason::SourceRejected)
                );
            }
            if idle {
                assert!(matches!(
                    send(b, "Notification", None),
                    IngressOutcome::Durable(_)
                ));
                e.capture().unwrap();
            }
            if prompt {
                assert!(matches!(
                    send(b, "UserPromptSubmit", None),
                    IngressOutcome::Durable(_)
                ));
            }
            append(&f.pane.b_path(), &novel(&f, "FIRST_REPLY"));
            if !prompt {
                assert!(matches!(send(b, "Stop", None), IngressOutcome::Durable(_)));
            }
            e.capture().unwrap();
            e.deliver(20).await;
            assert_eq!(f.posts(), expected, "{start} idle={idle} prompt={prompt}");
            drop(e);
            let mut restarted = f.engine();
            restarted.capture().unwrap();
            restarted.deliver(20).await;
            assert_eq!(f.posts(), expected);
        });
    }
}

fn link(f: &Fixture) -> SourceLink {
    f.channel()
        .rotation()
        .unwrap()
        .link(&f.b())
        .unwrap()
        .clone()
}
fn provisional(f: &Fixture, e: &mut Engine, copied: bool) {
    let bytes = format!(
        "{}{}",
        if copied { prefix(f) } else { String::new() },
        novel(f, "N_BODY")
    );
    f.publish_provisional(&bytes);
    e.capture().unwrap();
    pending(f);
    assert_eq!(link(f).hot_candidate.unwrap().parent, f.a());
}
fn refined(f: &Fixture, cause: &str) {
    let b = link(f);
    assert!(
        b.hot_candidate.is_none(),
        "late {cause} must revoke automatic eligibility"
    );
    if matches!(cause, "clear" | "startup") {
        assert_eq!(b.boundary, Boundary::Owed { from: 0 });
        assert_eq!(b.parent, None);
    } else if cause == "resume" {
        pending(f);
        assert_eq!(b.parent, None);
    } else {
        assert_eq!(b.parent, Some(f.a()));
        assert_eq!(
            b.boundary,
            Boundary::Owed {
                from: prefix(f).len() as u64
            }
        );
    }
}
#[test]
fn refinement_survives_restart_before_checkpoint_and_duplicate_hook() {
    for cause in ["clear", "resume", "fork", "compact"] {
        run(async |f| {
            f.initialize(0);
            let mut e = f.engine();
            e.capture().unwrap();
            provisional(&f, &mut e, cause != "clear");
            let checkpoint = f
                .root
                .join("o_store")
                .join(f.pane.channel.get().to_string())
                .join("binding_checkpoint");
            let before = std::fs::read(&checkpoint).unwrap();
            hook(&f, cause);
            e.sources.follow(&mut e.writer).unwrap();
            assert!(link(&f).hot_candidate.is_none());
            drop(e);
            std::fs::write(&checkpoint, before).unwrap();
            let mut e = f.engine();
            hook(&f, cause);
            f.gate.acquired();
            e.capture().unwrap();
            e.deliver(100).await;
            refined(&f, cause);
            let expected = if cause == "resume" {
                vec!["A_BODY"]
            } else {
                vec!["A_BODY", "N_BODY"]
            };
            assert_eq!(f.posts(), expected);
            if cause != "resume" {
                f.assert_posted("N", &novel(&f, "N_BODY"));
            }
            drop(e);
            let mut e = f.engine();
            e.capture().unwrap();
            e.deliver(100).await;
            assert_eq!(f.posts(), expected);
        });
    }
}
