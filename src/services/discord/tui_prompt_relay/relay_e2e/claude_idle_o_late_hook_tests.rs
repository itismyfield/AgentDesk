//! A discovered Pending source must yield to its later explicit re-pin.
use super::*;
use crate::services::session_host;
use crate::services::tui_o::store::rotation::SourceLink;

fn hook_request(f: &Fixture, cause: &str) -> impl FnOnce() + Send + 'static {
    use crate::services::claude_tui::hook_server::observation_ingress::{
        IngressOutcome, observe_binding_hook,
    };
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
    let command = f.pane.a.clone();
    let session = f.pane.b.clone();
    let payload = serde_json::json!({"hook_event_name":"SessionStart","session_id":f.pane.b,"transcript_path":f.pane.b_path(),"source":cause});
    move || {
        assert!(matches!(
            observe_binding_hook(
                "claude",
                "SessionStart",
                Some(&command),
                Some(&session),
                &payload,
                &headers
            ),
            IngressOutcome::Durable(_)
        ));
    }
}
fn hook(f: &Fixture, cause: &str) {
    hook_request(f, cause)();
}
fn link(f: &Fixture) -> SourceLink {
    f.channel()
        .rotation()
        .unwrap()
        .link(&f.b())
        .unwrap()
        .clone()
}
async fn provisional(f: &Fixture, e: &mut Engine, copied: bool) {
    let bytes = format!(
        "{}{}",
        if copied { prefix(f) } else { String::new() },
        novel(f, "N_BODY")
    );
    f.discover(&bytes).await;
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
            provisional(&f, &mut e, cause != "clear").await;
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
            // Simulate the durable boundary replacement succeeding before checkpoint replacement.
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
