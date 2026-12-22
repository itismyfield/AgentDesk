use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::provider::ProviderKind;
#[cfg(unix)]
use crate::services::turn_orchestrator::queued_head::{
    PersistedHeadInjection, canonical_item, compat, mend::HeadAttempt, parse_snapshot,
    snapshot_json,
};
use poise::serenity_prelude::ChannelId;
use serde_json::json;
use std::path::{Path, PathBuf};

fn item(id: u64) -> PendingQueueItem {
    serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":7272,
        "source_message_ids":[id],"queued_generation":5,"text":"legacy original"}))
    .unwrap()
}

fn path(channel: u64) -> PathBuf {
    crate::services::turn_orchestrator::queued_head::pending_queue_file_path(
        &ProviderKind::Claude,
        "v2-migration",
        ChannelId::new(channel),
    )
    .unwrap()
}

fn seed(channel: u64, raw: &str) -> PathBuf {
    let file = path(channel);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, raw).unwrap();
    file
}

#[cfg(unix)]
fn legacy_attempt() -> HeadAttempt {
    HeadAttempt {
        nonce: "legacy-nonce".into(),
        transcript: "/legacy/session.jsonl".into(),
        session_id: "legacy-session".into(),
        file: (3, 4),
        offset: 9,
    }
}

#[cfg(unix)]
fn envelope(items: Vec<PendingQueueItem>, attempted: bool) -> String {
    let head = attempted.then(|| {
        let original = items[0].clone();
        let intervention =
            crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_item_to_intervention(
                original.clone(),
                std::time::SystemTime::now(),
                std::time::Instant::now(),
            );
        PersistedHeadInjection {
            identity: sources::identity(&original),
            original: canonical_item(&intervention, ChannelId::new(7272)),
            phase: HeadPhase::MayHaveSent,
            attempt: Some(legacy_attempt()),
        }
    });
    let meta = SnapshotMeta {
        head_injection: head,
        terminal_identities: vec![sources::identity(&item(99))],
        ..Default::default()
    };
    snapshot_json(items, Some(&meta)).unwrap()
}

fn adopt(file: &Path, channel: u64) -> Result<Owner, String> {
    Owner::adopt(file.to_path_buf(), format!("migration-{channel}"))
}

#[cfg(unix)]
#[test]
fn legacy_shapes_migrate_once_without_inventing_provenance() {
    let _root = TestRuntimeRootGuard::new();
    let shapes = [
        (
            "array",
            serde_json::to_string(&vec![item(100)]).unwrap(),
            true,
        ),
        ("envelope", envelope(vec![item(100)], false), true),
        ("metadata-only", envelope(vec![], false), true),
        ("attempted", envelope(vec![item(100)], true), true),
        ("unknown", "{\"version\":3,\"items\":[]}".into(), false),
        ("corrupt", "{\"version\":1,\"items\":[".into(), false),
    ];
    for (n, (shape, raw, migrates)) in shapes.into_iter().enumerate() {
        let channel = 727_500 + n as u64;
        let file = seed(channel, &raw);
        let Ok(mut owner) = adopt(&file, channel) else {
            assert!(!migrates, "{shape} must migrate");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), raw, "{shape} kept");
            continue;
        };
        assert!(migrates, "{shape} must be refused");
        let migrated = std::fs::read_to_string(&file).unwrap();
        assert!(matches!(
            compat::inspect(&migrated),
            Ok(compat::SnapshotRead::ReadOnlyV2(_))
        ));
        assert!(
            parse_snapshot(&migrated).is_err(),
            "{shape}: old reader refuses V2"
        );
        assert!(compat::require_legacy_write(&file).is_err());
        assert!(
            adopt(&file, channel + 1).is_err(),
            "{shape}: namespace is explicit"
        );
        drop(adopt(&file, channel).unwrap());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            migrated,
            "{shape}: once"
        );
        if shape == "attempted" {
            let head = owner.snapshot.head_injection.as_ref().unwrap();
            assert!(head.attempt.is_none(), "no provider or target is invented");
            assert_eq!(head.legacy_attempt, Some(legacy_attempt()));
            owner.tick(0).unwrap();
            let retained = &owner.snapshot.retained_inputs[0].input;
            assert_eq!(retained.legacy_attempt, Some(legacy_attempt()));
            assert!(
                owner.snapshot.items.is_empty(),
                "possibly sent is never re-queued"
            );
        }
        if shape != "array" {
            assert_eq!(owner.snapshot.closed.terminals().count(), 1, "{shape}");
        }
    }
}
