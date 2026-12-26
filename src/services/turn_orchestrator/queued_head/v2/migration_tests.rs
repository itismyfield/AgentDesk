use super::*;
use crate::config::TestRuntimeRootGuard;
use serde_json::json;
use std::path::PathBuf;

fn seed(channel: u64, raw: &str) -> PathBuf {
    let file = crate::services::turn_orchestrator::queued_head::pending_queue_file_path(
        &crate::services::provider::ProviderKind::Claude,
        "v2-migration",
        poise::serenity_prelude::ChannelId::new(channel),
    )
    .unwrap();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, raw).unwrap();
    file
}

#[test]
fn retired_legacy_shapes_are_refused_without_changing_original_bytes() {
    let _root = TestRuntimeRootGuard::new();
    let item = json!({"author_id":7,"message_id":100,"channel_id":7272,
        "source_message_ids":[100],"queued_generation":5,"text":"legacy original"});
    let identity = json!({"primary":100,"queued_generation":5,
        "sources":[{"message_id":100,"queued_generation":5}]});
    let shapes = [
        json!([item]).to_string(),
        json!({"version":1,"items":[item]}).to_string(),
        json!({"version":1,"items":[],"terminal_identities":[identity]}).to_string(),
        json!({"version":1,"items":[item],"head_injection":{
            "phase":"may_have_sent","identity":identity,"original":item
        }})
        .to_string(),
        json!({"version":3,"items":[]}).to_string(),
        "{\"version\":1,\"items\":[".into(),
    ];
    for (n, raw) in shapes.into_iter().enumerate() {
        let channel = 727_500 + n as u64;
        let file = seed(channel, &raw);
        assert!(super::super::super::compat::inspect(&raw).is_err());
        assert!(Owner::adopt(file.clone(), format!("migration-{channel}")).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), raw);
        let marker = file.with_extension("dispatch");
        std::fs::write(&marker, b"old dispatch evidence").unwrap();
        assert!(Owner::adopt(file.clone(), format!("migration-{channel}")).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), raw);
        assert_eq!(std::fs::read(&marker).unwrap(), b"old dispatch evidence");
    }
}

#[test]
fn restored_v2_terminal_anchor_and_legacy_attempt_provenance_are_preserved() {
    let _root = TestRuntimeRootGuard::new();
    let original = json!({"author_id":7,"message_id":100,"channel_id":7272,
        "source_message_ids":[100],"queued_generation":5,"text":"original"});
    let identity = |id: u64| {
        json!({"primary":id,"queued_generation":5,
        "sources":[{"message_id":id,"queued_generation":5}]})
    };
    let legacy_attempt = json!({"nonce":"legacy-nonce","transcript":"/test/legacy",
        "session_id":"legacy-session","file":[3,4],"offset":9});
    let raw = json!({"version":2,"items":[original],"head_injection":{
        "identity":identity(100),"original":original,"phase":"unknown",
        "attempt":null,"payload":null,"confirmation_deadline_ms":null,
        "legacy_attempt":legacy_attempt
    },"retained_inputs":[],"terminal_identities":[{"identity":identity(99),
        "settled_at_ms":UNANCHORED}],"namespace":"migration"});
    let file = seed(727_601, &raw.to_string());
    let mut owner = Owner::adopt(file.clone(), "migration".into()).unwrap();
    assert!(Owner::adopt(file.clone(), "other".into()).is_err());
    assert!(
        owner
            .snapshot
            .head_injection
            .as_ref()
            .unwrap()
            .attempt
            .is_none()
    );
    owner.tick(1000).unwrap();
    assert!(owner.snapshot.items.is_empty());
    let saved = owner.json().unwrap();
    assert_eq!(
        saved["retained_inputs"][0]["input"]["legacy_attempt"],
        legacy_attempt
    );
    assert_eq!(saved["terminal_identities"][0]["settled_at_ms"], 1000);
    drop(owner);
    let restored = Owner::adopt(file, "migration".into()).unwrap();
    assert_eq!(restored.json().unwrap(), saved);
}
