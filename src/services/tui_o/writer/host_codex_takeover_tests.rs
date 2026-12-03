//! A reserved Codex channel taken over through the real host: only a rollout bound after the
//! baseline whose bytes still hold no output commits, and Legacy sends nothing once it does.

use super::*;
use crate::config::Config;
use chrono::DateTime;
use std::collections::BTreeMap;

#[path = "host_codex_turn_mark_tests.rs"]
mod turn_mark;

/// The boot snapshot of `channel` reserved for late adoption and selected for turn mode.
fn reserve(channel: u64) -> test_override::ChannelsGuard {
    let pending = |_: &_, _| Ok(BTreeMap::from([(channel, Adoption::Pending)]));
    let boot = booted(channel, pending);
    assert!(boot.candidate(channel).unwrap().late_adopt_origin());
    test_override::force_boot(boot)
}

/// The boot snapshot of `channel` seeded from the store under `root` as a process start reads it.
fn rebooted(channel: u64, root: &std::path::Path) -> test_override::ChannelsGuard {
    let stored = |channels: &_, _| {
        Ok(crate::services::tui_o::channel_policy::stored(
            Some(root),
            channels,
        ))
    };
    test_override::force_boot(booted(channel, stored))
}

fn booted(
    channel: u64,
    stored: impl FnOnce(
        &std::collections::BTreeSet<u64>,
        bool,
    ) -> std::io::Result<BTreeMap<u64, Adoption>>,
) -> BootChannels {
    let config: Config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id": "w", "name": "W",
            "channels": {"codex": {"id": channel.to_string(), "runtime": "tui"}}}],
        "tui_o": {"writer": {"channels": [channel], "late_adopt": true},
            "turn": {"channels": [channel]}}
    }))
    .unwrap();
    let boot = BootChannels::validate(&config).unwrap();
    boot.seeded_for_test(&config, stored).unwrap()
}

/// A first turn's opener and prompt.
fn opening() -> Vec<u8> {
    let at = Utc::now().to_rfc3339();
    [
        codex_line(serde_json::json!({"type": "event_msg", "timestamp": at,
            "payload": {"type": "task_started", "turn_id": "t1"}})),
        codex_line(serde_json::json!({"type": "response_item", "timestamp": at,
            "payload": {"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "hi"}]}})),
    ]
    .concat()
}

/// The prompt's own `user_message` mirror, which leaves the rollout before any output.
fn mirror() -> Vec<u8> {
    codex_line(
        serde_json::json!({"type": "event_msg", "timestamp": Utc::now().to_rfc3339(),
        "payload": {"type": "user_message", "message": "hi"}}),
    )
}

/// A fresh rollout through its first prompt, before any output.
fn prompted(session: &str) -> Vec<u8> {
    [metadata(session), opening()].concat()
}

struct Takeover {
    harness: Harness,
    io: Arc<TestIo>,
    tasks: Hosts,
    _reserved: test_override::ChannelsGuard,
}

/// A host whose channel already bound a rollout Legacy answered from before the baseline.
async fn hosted_over_old(channel: u64) -> Takeover {
    let harness = fresh_on(channel);
    harness.gate.acquired();
    let reserved = reserve(channel);
    p5::set_test_root(Some(harness._runtime.path()));
    let old = [metadata("s-codex"), answer("msg_0", "old answer")].concat();
    let (old, _) = rollout(&harness, "rollout-old.jsonl", &old);
    bind_late(channel, &old);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    io.late_enabled.store(true, Ordering::SeqCst);
    let tasks = start_codex(&harness, &io, &ready);
    polls(3).await;
    assert_eq!(
        adoption(channel),
        Adoption::Deferred,
        "the old rollout stays Legacy's"
    );
    assert!(!harness.store.has_channel_dir(channel));
    Takeover {
        harness,
        io,
        tasks,
        _reserved: reserved,
    }
}

fn legacy_sends(channel: u64) -> bool {
    !o_owns_tui_output_for_channel_reserving(channel, Some(CodexTui))
        .unwrap()
        .owned
}

fn init_sources(harness: &Harness, channel: u64) -> Vec<(SourceId, u64)> {
    let init = harness.store.read_init(channel).unwrap().unwrap();
    assert_eq!(init.initial_anchor, 0);
    (init.sources.into_iter())
        .map(|source| (source.source_id, source.delivery_start))
        .collect()
}

/// A new rollout through its first prompt commits from its first byte; Legacy then sends nothing,
/// O posts the turn's answer once, a later rollout is followed and a restart reposts nothing.
#[tokio::test(start_paused = true)]
async fn a_new_rollout_before_any_output_commits_and_o_posts_its_answer_once() {
    const CODEX: u64 = 61_811;
    let Takeover {
        harness,
        io,
        tasks,
        _reserved,
    } = hosted_over_old(CODEX).await;
    let (path, source) = rollout(&harness, "rollout-new.jsonl", &prompted("s-codex"));
    bind_late(CODEX, &path);
    polls(3).await;
    assert_eq!(
        adoption(CODEX),
        Adoption::Committed,
        "{:?}",
        io.alarms.halted()
    );
    assert_eq!(init_sources(&harness, CODEX), [(source.clone(), 0)]);
    let origin = harness.store.read_init_origin(CODEX).unwrap();
    assert_eq!(
        origin,
        crate::services::tui_o::store::InitOrigin::LateCodexTakeover
    );
    assert!(io.calls().contains(&("fence", CODEX)) && io.calls().contains(&("adopted", CODEX)));
    assert!(
        !legacy_sends(CODEX),
        "Legacy sends no body once O committed"
    );

    append(&path, &answer("msg_1", "the answer"));
    polls(3).await;
    assert_eq!(
        harness.port.posts(),
        ["the answer"],
        "{:?}",
        io.alarms.halted()
    );
    let (next, _) = rollout(&harness, "rollout-next.jsonl", &metadata("s-codex"));
    bind_late(CODEX, &next);
    polls(3).await;
    append(&next, &answer("msg_2", "the next answer"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["the answer", "the next answer"]);
    restart_posts_nothing(&harness, tasks, &source).await;
}

#[path = "host_codex_first_proof_tests.rs"]
mod first_proof;
