use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::cutover::test_override;
use crate::services::tui_o::store::*;

fn fixture(channel: u64) -> Initialized {
    serde_json::from_value(serde_json::json!({
        "channel": channel, "sources": [], "initial_anchor": 100,
        "build_digest": "fixture", "at": "2026-11-12T00:00:00Z"
    }))
    .unwrap()
}

#[test]
fn thread_children_old_reader_keeps_unbound_init_without_writes() {
    use crate::services::tui_o::channel_policy::{self, BootChannels};
    let root = tempfile::tempdir().unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
        .unwrap()
        .unwrap();
    let channel = root.path().join("o_store/43");
    std::fs::create_dir(&channel).unwrap();
    let mut record = serde_json::to_value(fixture(43)).unwrap();
    record["policy_parent"] = serde_json::json!(42);
    let original = serde_json::to_vec(&record).unwrap();
    std::fs::write(channel.join("init"), &original).unwrap();
    let config = serde_json::from_value(serde_json::json!({
        "server":{}, "agents":[{"id":"a","name":"A","channels":{"claude":{"id":"42","runtime":"tui"}}}],
        "tui_o":{"writer":{"all_tui":false,"channels":[42]}}
    })).unwrap();
    let boot = BootChannels::validate(&config)
        .unwrap()
        .seeded_for_test(&config, |selected, _| {
            let committed = store.channels_with_init()?;
            let channels = selected.union(&committed).copied().collect();
            Ok(channel_policy::stored(Some(root.path()), &channels))
        })
        .unwrap();
    assert!(boot.channels().contains(&43));
    assert_eq!(boot.kind(43), None);
    assert_eq!(
        boot.candidate(43).unwrap().peek(),
        channel_policy::Adoption::Committed
    );
    assert_eq!(boot.kind(42), Some(RuntimeHandoffKind::ClaudeTui));
    let forced = test_override::force_boot(boot);
    let ownership = crate::services::tui_o::cutover::boot_ownership();
    let unbound = ownership.iter().find(|entry| entry.0 == 43).unwrap();
    assert_eq!(unbound.1, None);
    assert!(unbound.2.is_none());
    assert_eq!(std::fs::read(channel.join("init")).unwrap(), original);
    drop(forced);
}
fn boot() -> crate::services::tui_o::channel_policy::BootChannels {
    let config = serde_json::from_value(serde_json::json!({
        "server": {}, "agents": [{"id":"a","name":"A","channels":{"claude":{"id":"42","runtime":"tui"}}}],
        "tui_o":{"writer":{"all_tui":false,"channels":[42]}}
    })).unwrap();
    crate::services::tui_o::channel_policy::BootChannels::validate(&config).unwrap()
}

fn surface(
    kind: poise::serenity_prelude::ChannelType,
) -> Option<crate::services::session_host::surface_policy::VerifiedSurface> {
    let channel = serde_json::from_value(serde_json::json!({
        "id": "43", "parent_id": "42", "type": kind, "name": "fixture"
    }))
    .unwrap();
    crate::services::session_host::surface_policy::VerifiedSurface::from_discord_for_test(
        &channel,
        RuntimeHandoffKind::ClaudeTui,
    )
}

fn init_child(store: &OStore, parent: bool, enabled: bool, proof: bool) -> Result<(), StoreError> {
    let mut init = fixture(43);
    if parent {
        init.policy_parent = Some(42);
    }
    let verified = surface(poise::serenity_prelude::ChannelType::PublicThread).unwrap();
    store.init_channel_checked_for_test(
        &init,
        InitOrigin::Fresh,
        &boot().init_scope_view_for_test(),
        proof.then_some(&verified),
        enabled,
    )
}

#[test]
fn thread_children_only_verified_discord_threads_can_publish() {
    use poise::serenity_prelude::ChannelType;
    assert!(surface(ChannelType::Text).is_none());
    assert!(surface(ChannelType::Category).is_none());
    for kind in [
        ChannelType::PublicThread,
        ChannelType::PrivateThread,
        ChannelType::NewsThread,
    ] {
        assert!(surface(kind).is_some());
    }
    for (parent, enabled, proof) in [
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, dir.path())
            .unwrap()
            .unwrap();
        assert!(init_child(&store, parent, enabled, proof).is_err());
        assert_eq!(
            std::fs::read_dir(dir.path().join("o_store"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn thread_children_floor_precedes_init_and_survives_init_failure() {
    let dir = tempfile::tempdir().unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, dir.path())
        .unwrap()
        .unwrap();
    // Fail the first attempt to lay out the child: the floor must already be durable.
    let child = dir.path().join("o_store/43");
    std::fs::write(&child, b"blocked").unwrap();
    assert!(init_child(&store, true, true, true).is_err());
    assert_eq!(
        std::fs::read(dir.path().join("o_store/thread_children.floor")).unwrap(),
        b"1\n"
    );
    std::fs::remove_file(child).unwrap();
    init_child(&store, true, true, true).unwrap();
    assert_eq!(
        store.read_init(43).unwrap().unwrap().policy_parent,
        Some(42)
    );
}

#[test]
fn thread_children_raw_parent_and_wrong_provider_are_rejected_before_floor() {
    let dir = tempfile::tempdir().unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, dir.path())
        .unwrap()
        .unwrap();
    let valid = surface(poise::serenity_prelude::ChannelType::PublicThread).unwrap();
    for parent in [0, 43, 99] {
        let mut init = fixture(43);
        init.policy_parent = Some(parent);
        assert!(
            store
                .init_channel_checked_for_test(
                    &init,
                    InitOrigin::Fresh,
                    &boot().init_scope_view_for_test(),
                    Some(&valid),
                    true
                )
                .is_err()
        );
    }
    let channel = serde_json::from_value(serde_json::json!({
        "id": "43", "parent_id": "42", "type": 10, "name": "fixture"
    }))
    .unwrap();
    let wrong =
        crate::services::session_host::surface_policy::VerifiedSurface::from_discord_for_test(
            &channel,
            RuntimeHandoffKind::CodexTui,
        )
        .unwrap();
    let mut init = fixture(43);
    init.policy_parent = Some(42);
    assert!(
        store
            .init_channel_checked_for_test(
                &init,
                InitOrigin::Fresh,
                &boot().init_scope_view_for_test(),
                Some(&wrong),
                true
            )
            .is_err()
    );
    assert_eq!(
        std::fs::read_dir(dir.path().join("o_store"))
            .unwrap()
            .count(),
        0
    );
}

#[cfg(unix)]
#[test]
fn thread_children_symlink_floor_never_authorizes_init() {
    let dir = tempfile::tempdir().unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, dir.path())
        .unwrap()
        .unwrap();
    let target = dir.path().join("target");
    std::fs::write(&target, b"1\n").unwrap();
    std::os::unix::fs::symlink(&target, dir.path().join("o_store/thread_children.floor")).unwrap();
    assert!(init_child(&store, true, true, true).is_err());
    assert!(!store.has_channel_dir(43));
    assert_eq!(std::fs::read(target).unwrap(), b"1\n");
}

#[test]
fn thread_children_store_admission_and_build_info_switch_together() {
    let dir = tempfile::tempdir().unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, dir.path())
        .unwrap()
        .unwrap();
    let mut init = fixture(43);
    init.policy_parent = Some(42);
    let verified = surface(poise::serenity_prelude::ChannelType::PublicThread).unwrap();
    let scope = boot().init_scope_view_for_test();
    let admitted = store
        .begin_era_as_for_test(&init, InitOrigin::Fresh, &scope, Some(&verified))
        .is_ok();
    let reported = crate::cli::build_info::build_info_json()["o_store_thread_children"] == true;
    // The deploy guard trusts build-info, so it must say exactly what the store admits.
    assert_eq!(admitted, reported);
}
