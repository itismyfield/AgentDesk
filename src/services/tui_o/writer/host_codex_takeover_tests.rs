//! A reserved Codex channel taken over through the real host: only a rollout bound after the
//! baseline whose bytes still hold no output commits, and Legacy sends nothing once it does.

use super::*;
use crate::config::Config;
use std::collections::BTreeMap;

use crate::services::tui_o::channel_policy::BootChannels;

/// The boot snapshot of `channel` reserved for late adoption and selected for turn mode.
fn reserve(channel: u64) -> test_override::ChannelsGuard {
    let pending = |_: &_, _| Ok(BTreeMap::from([(channel, Adoption::Pending)]));
    let boot = booted(channel, pending);
    assert!(boot.candidate(channel).unwrap().late_adopt_origin());
    test_override::force_boot(boot)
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

fn init_sources(harness: &Harness, channel: u64) -> Vec<(SourceId, u64)> {
    let init = harness.store.read_init(channel).unwrap().unwrap();
    assert_eq!(init.initial_anchor, 0);
    (init.sources.into_iter())
        .map(|source| (source.source_id, source.delivery_start))
        .collect()
}

#[path = "host_codex_first_proof_tests.rs"]
mod first_proof;
