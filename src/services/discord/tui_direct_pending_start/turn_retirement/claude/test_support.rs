use std::path::Path;

use serde_json::json;

use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::store::{InitSource, Initialized, StoreConfig};
use crate::services::tui_prompt_dedupe::binding_events as p5;

pub(super) const SESSION: &str = "c1a0de00-0000-4000-8000-000000007619";

pub(super) fn line(value: serde_json::Value) -> String {
    format!("{value}\n")
}

/// A transcript through its first prompt, with no output: what the takeover committed.
pub(super) fn prompted(root: &Path, channel: u64) -> SourceBinding {
    let path = root.join(format!("claude-{channel}.jsonl"));
    let text = [
        line(json!({"type": "mode", "mode": "normal", "sessionId": SESSION})),
        line(json!({"type": "user", "sessionId": SESSION, "uuid": "u1",
            "message": {"role": "user", "content": "hi"}})),
    ]
    .concat();
    std::fs::write(&path, text).unwrap();
    SourceBinding {
        channel_id: channel,
        provider: ShadowProvider::Claude,
        source: source_id_for(SESSION, &path).unwrap(),
    }
}

/// The store's init as a Claude takeover writes it, over `source` from its first byte.
pub(super) fn taken(root: &Path, channel: u64, source: &SourceId) {
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root);
    let init = Initialized {
        initial_binding_seq: None,
        policy_parent: None,
        channel,
        sources: vec![InitSource {
            source_id: source.clone(),
            delivery_start: 0,
            prefix_hash: String::new(),
        }],
        initial_anchor: 0,
        build_digest: "test".into(),
        at: chrono::Utc::now(),
    };
    let origin = InitOrigin::LateClaudeTakeover;
    store
        .unwrap()
        .unwrap()
        .init_fixture_channel_as(&init, origin)
        .unwrap();
}

/// Binds `source` once per nonce, in order, as the hook logs it.
pub(super) fn bound(root: &Path, channel: u64, source: &SourceId, nonces: &[&str]) {
    let binds: Vec<_> = nonces.iter().map(|nonce| (source, *nonce)).collect();
    binds_of(root, channel, &binds);
}

/// Each bind in order; a later source than the first is a clear's.
pub(super) fn binds_of(root: &Path, channel: u64, binds: &[(&SourceId, &str)]) {
    let mut text = Vec::new();
    for (seq, (source, nonce)) in (1..).zip(binds) {
        let first = *source == binds[0].0;
        let event = p5::BindingEvent {
            seq,
            channel_id: channel,
            provider: "claude".into(),
            tmux_session: "tmux-claude".into(),
            execution_nonce: Some((*nonce).into()),
            old: (!first).then(|| binds[0].0.clone()),
            new: p5::BindingTarget::Source((*source).clone()),
            cause: if first {
                p5::BindingCause::Startup
            } else {
                p5::BindingCause::Clear
            },
            parent_hint: None,
            evidence: p5::BindingEvidence {
                hook_event: None,
                received_at: chrono::Utc::now(),
            },
            committed_at: chrono::Utc::now(),
        };
        text.extend(serde_json::to_vec(&event).unwrap());
        text.push(b'\n');
    }
    let dir = root.join(p5::BINDING_EVENTS_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{channel}.log")), text).unwrap();
    p5::set_test_root(Some(root));
}

/// A Claude takeover of `channel` from a prompted transcript bound once under `nonce`.
pub fn seed_takeover(root: &Path, channel: u64, nonce: &str) -> SourceBinding {
    let takeover = prompted(root, channel);
    taken(root, channel, &takeover.source);
    bound(root, channel, &takeover.source, &[nonce]);
    takeover
}
