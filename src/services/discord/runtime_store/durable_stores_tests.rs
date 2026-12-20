//! The force-clear report, delivery record and watcher owner context flush nothing past a failed
//! publication, flush the new bytes with their chain, and keep a save whose later flush fails.

use super::*;
use crate::services::discord::outbound::delivery_record;
fn fail(steps: Vec<Step>) -> Plan {
    Plan {
        fail: steps,
        ..Plan::default()
    }
}

/// A confirmed send's delivery record is not published past a failed rename, is flushed once
/// published, and stays (the body still reads as delivered) when the later flush fails.
#[test]
fn delivery_record_publication_keeps_delivered_content() {
    if !PARENT_DIR_FSYNC_FLUSHES {
        return; // no directory flush to observe; `windows_contract` covers this platform
    }
    let env = RootEnv::new();
    let provider = ProviderKind::Codex;
    let tmux = "AgentDesk-codex-durable-7234";
    let channel = |id: u64| ChannelId::new(id);
    let record = |id: u64| {
        env.runtime()
            .join("discord_delivery_records/codex")
            .join(format!("{id}.json"))
    };
    let record_body = |id: u64| {
        delivery_record::record_delivered_content_fingerprint(&provider, channel(id), tmux, "body")
    };
    let watch = Watch::new(env.root(), Plan::default());

    let armed = rename_fault::Armed::new(&record(7_234_810));
    record_body(7_234_810);
    assert!(!armed.evidence().1.is_empty(), "a real rename failure");
    assert!(!record(7_234_810).exists());
    assert!(flushes_of(&watch, &record(7_234_810), Step::ParentSync).is_empty());
    drop(armed);

    record_body(7_234_811);
    let bytes = fs::read_to_string(record(7_234_811)).unwrap();
    assert_eq!(
        flushes_of(&watch, &record(7_234_811), Step::ParentSync),
        vec![(true, Some(bytes))]
    );
    drop(watch);

    let _failing = Watch::new(env.root(), fail(vec![Step::ParentSync, Step::Ancestors]));
    record_body(7_234_812);
    let seen = delivery_record::recent_delivered_content_matches(
        &provider,
        channel(7_234_812),
        tmux,
        "body",
    );
    assert!(
        seen,
        "the delivered body is not forgotten after a flush failure"
    );
}

/// The watcher owner context is published durably and a flush failure after its rename is
/// reported as written.
#[test]
fn watcher_owner_context_is_published_durably() {
    if !PARENT_DIR_FSYNC_FLUSHES {
        return; // no directory flush to observe; `windows_contract` covers this platform
    }
    let env = RootEnv::new();
    let provider = ProviderKind::Codex;
    let context = |id: u64| {
        env.runtime()
            .join("discord_delivery_owner_context/codex")
            .join(format!("{id}.json"))
    };
    let write = |id: u64| {
        delivery_record::record_watcher_owner_channel_context(
            &provider,
            ChannelId::new(id),
            ChannelId::new(9),
            "AgentDesk-codex-durable-owner",
        )
    };
    let watch = Watch::new(env.root(), Plan::default());
    let armed = rename_fault::Armed::new(&context(7_234_820));
    write(7_234_820).unwrap_err();
    assert!(!context(7_234_820).exists());
    assert!(flushes_of(&watch, &context(7_234_820), Step::ParentSync).is_empty());
    drop(armed);

    write(7_234_821).unwrap();
    let bytes = fs::read_to_string(context(7_234_821)).unwrap();
    assert_eq!(
        flushes_of(&watch, &context(7_234_821), Step::ParentSync),
        vec![(true, Some(bytes))]
    );
    drop(watch);

    let _failing = Watch::new(env.root(), fail(vec![Step::ParentSync]));
    write(7_234_822).unwrap();
    assert!(context(7_234_822).exists());
}
