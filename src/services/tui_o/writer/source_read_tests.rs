//! Real hook ingress and channel log exercise source reads with production permission.
#![cfg(unix)]

use super::{
    WriterConfig, actor,
    binding::{self, BindingEvents},
    owed::test_support::owed_writer,
    source_read_support::{A, Fixture, PROMPT, append, polls, posted, response, unit},
};
use crate::config::TestEnvVarGuard;
use crate::services::{
    claude_tui::hook_server::observation_ingress::observe_binding_hook,
    provider::CancelToken,
    tui_o::shadow::ShadowProvider,
    tui_prompt_dedupe::{
        self as dedupe,
        binding_context::{
            BINDING_HEADER, CapturedContext, HookBindingEnvelope, ObservedHookProcess,
        },
        binding_events,
    },
};
use chrono::Duration;
use serde_json::json;
use std::{fs, sync::Arc};
use tokio::sync::watch;

const B: &str = "019e660d-4859-7522-9cee-8ba7c4e7c744";

async fn resume_older_native_header(delayed_descriptor: bool, prior_execution: bool) {
    let mut f = Fixture::new(true);
    let prior_context = prior_execution.then(|| {
        f.header(B);
        f.send(B, "session-start", "startup", Some(f.time(2)), None);
        assert_eq!(f.fold().verified.unwrap().source.session_id, B);
        assert_eq!(f.current().session_id.as_deref(), Some(B));
        f.next_fresh(f.time(1) + Duration::days(1))
    });
    f.header(A);
    f.send(A, "session-start", "startup", Some(f.time(2)), None);
    assert_eq!(f.fold().verified.unwrap().source.session_id, A);
    assert_eq!(f.current().session_id.as_deref(), Some(A));
    append(&f.path(A), &unit("a", "initial A"));
    let (store, opened) = f.store();
    let (writer, port) = owed_writer(opened);
    let (stop, stopped) = watch::channel(false);
    let (_command_port, receiver) = actor::codex_submission::Port::new(1);
    let task = actor::codex_submission::spawning(receiver, || {
        actor::spawn_projecting(
            &WriterConfig {
                enabled: true,
                ..Default::default()
            },
            None,
            writer,
            ShadowProvider::Codex,
            Arc::new(f.log()),
            (
                stopped,
                watch::channel(false).0,
                watch::channel(None).0,
                actor::Owing::default(),
            ),
        )
    })
    .unwrap();
    polls().await;
    assert_eq!(port.posts(), vec!["initial A"]);
    assert_eq!(posted(&f.reopened(&store)), 1);

    let old_header = f.context.created_at - Duration::days(1);
    let retained = f.path(B).with_extension("prior");
    if prior_execution && delayed_descriptor {
        fs::rename(f.path(B), &retained).unwrap();
    } else if !prior_execution && !delayed_descriptor {
        f.header_at(B, old_header);
    }
    if let Some(previous) = prior_context {
        let log = f.log_bytes();
        f.send(
            B,
            "session-start",
            "resume",
            Some(f.time(3)),
            Some(previous),
        );
        for time in [None, Some(f.time(2)), Some(f.time(1))] {
            f.send(B, "session-start", "resume", time, None);
        }
        assert_eq!(
            f.log_bytes(),
            log,
            "wrong nonce and unordered switches cannot append"
        );
        assert_eq!(f.current().session_id.as_deref(), Some(A));
    }
    f.send(B, "session-start", "resume", Some(f.time(3)), None);
    if delayed_descriptor {
        assert_eq!(f.fold().pending.len(), 1);
        assert!(dedupe::runtime_binding_for_tmux_session(&f.context.tmux_session).is_none());
        if prior_execution {
            fs::rename(&retained, f.path(B)).unwrap();
        } else {
            f.header_at(B, old_header);
        }
        dedupe::codex_verified::resolve_registered_claims();
    }
    if prior_execution {
        let log = f.log_bytes();
        binding_events::forget_channel_for_tests(f.context.channel_id.unwrap());
        dedupe::reset_state_for_tests();
        let replay = binding_events::codex::read_ownership(&f.context)
            .expect("durable B proof must replay after clearing only memory caches");
        assert_eq!(
            replay.verified.unwrap().source.session_id,
            B,
            "N1 must explicitly resume N0 B"
        );
        assert!(replay.pending.is_empty());
        assert_eq!(f.log_bytes(), log, "replay cannot rewrite durable history");
        dedupe::register_tmux_channel(&f.context.tmux_session, f.context.channel_id.unwrap());
        dedupe::codex_verified::resolve_registered_claims();
    }
    assert!(f.fold().pending.is_empty(), "older resume must resolve");
    assert_eq!(f.fold().verified.unwrap().source.session_id, B);
    assert_eq!(f.current().session_id.as_deref(), Some(B));
    assert!(!dedupe::codex_verified_input_blocked(
        &f.context.tmux_session
    ));
    append(&f.path(B), &unit("b", "older B"));
    polls().await;
    assert_eq!(port.posts(), vec!["initial A", "older B"]);
    assert_eq!(posted(&f.reopened(&store)), 2);

    f.send(A, "session-start", "resume", Some(f.time(4)), None);
    assert!(f.fold().pending.is_empty());
    assert_eq!(f.fold().verified.unwrap().source.session_id, A);
    assert_eq!(f.current().session_id.as_deref(), Some(A));
    append(&f.path(A), &unit("a-resumed", "resumed A"));
    polls().await;
    assert_eq!(port.posts(), vec!["initial A", "older B", "resumed A"]);
    assert_eq!(posted(&f.reopened(&store)), 3);
    stop.send(true).unwrap();
    assert!(task.await.unwrap().is_none());
}

#[tokio::test(start_paused = true)]
async fn source_read_prior_execution_resume_posts_and_replays() {
    resume_older_native_header(false, true).await;
}
