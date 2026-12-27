use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_presence::activity::reading_now;
use crate::services::discord::turn_presence::activity::tests::{log_turn_source, settled_reason};
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::provider::ProviderKind;

#[tokio::test(flavor = "current_thread")]
async fn s1_restarted_admitted_hosted_rejects_archived_source_and_reads_current_transcript_pg() {
    let rig = Rig::new_on(make, 69_185_101, true, false).await;
    let provider = ProviderKind::Claude;
    let name = rig.name();
    let previous = rig.root.path().join("previous.jsonl");
    let current = rig.root.path().join("current.jsonl");
    std::fs::write(
        &previous,
        "{\"type\":\"user\",\"uuid\":\"old\",\"message\":{\"content\":\"old\"}}\n",
    )
    .unwrap();
    std::fs::write(
        &current,
        "{\"type\":\"user\",\"uuid\":\"fresh\",\"message\":{\"content\":\"fresh\"}}\n",
    )
    .unwrap();
    let _turn = rig.bind_transcript(&provider, &current).await;
    let path = rig
        .root
        .path()
        .join(crate::services::tui_prompt_dedupe::binding_events::BINDING_EVENTS_DIR)
        .join(format!("{}.log", rig.channel));
    let current_log = std::fs::read(&path).unwrap();
    assert_eq!(
        settled_reason(&rig.shared, &provider, rig.channel.get()).await,
        "open"
    );
    log_turn_source(
        &provider,
        rig.channel.get(),
        &name,
        "archived-incarnation",
        &previous,
    );
    crate::services::tui_prompt_dedupe::binding_events::forget_channel_for_tests(rig.channel.get());
    let archive_only = reading_now(&rig.shared, &provider, rig.channel).await;
    assert_eq!(
        archive_only.observed.activity,
        crate::services::discord::turn_presence::activity::Activity::Unknown
    );
    assert_ne!(archive_only.session(), Some("old"));
    std::fs::write(&path, &current_log).unwrap();
    crate::services::tui_prompt_dedupe::binding_events::forget_channel_for_tests(rig.channel.get());
    assert_eq!(
        settled_reason(&rig.shared, &provider, rig.channel.get()).await,
        "open"
    );
    assert_eq!(std::fs::read(path).unwrap(), current_log);
}
