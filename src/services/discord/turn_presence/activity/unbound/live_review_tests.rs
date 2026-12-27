use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::commands::control::codex_clear_relaunch_tests::settled_owner_observation;
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::turn_presence::activity::unbound::live::live_snapshot_hook_test_support::{
    PAUSES, Pause, PauseGuard,
};
use crate::services::discord::turn_presence::activity::unbound::live::{
    Stamp, marker_path, read,
};
use crate::services::discord::turn_presence::activity::{
    Activity, Watch, lock, observed,
};
use crate::services::discord::adk_session;
use crate::services::provider::ProviderKind;
use crate::services::session_host;
use poise::serenity_prelude::ChannelId;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[path = "collection_publication_tests.rs"]
mod collection_publication_tests;
#[path = "effect_read_defer_tests.rs"]
mod effect_read_defer_tests;

async fn publish(stamp: &Stamp, watch: &Mutex<Watch>) -> Option<()> {
    let calls = AtomicUsize::new(0);
    let result = stamp
        .publish(watch, || {
            calls.fetch_add(1, Ordering::SeqCst);
        })
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        usize::from(result.is_some()),
        "publication callback disagrees with accepted result"
    );
    result
}

#[tokio::test(flavor = "current_thread")]
async fn s1e_publication_fallback_change_pg() {
    let rig = Rig::new_on(make, 69_182_003, true, false).await;
    let watch = rig.watch();
    let (answer, stamp) = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            read(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
                watch.clone(),
            )
        },
        |sample| sample.0.reason == "superseded",
    )
    .await;
    assert_eq!(
        answer,
        observed(Activity::Idle, "no_session"),
        "positive absence failed"
    );
    assert!(
        stamp.snapshot.is_some(),
        "Unknown error stamp is not an absence control"
    );
    assert!(publish(&stamp, &watch).await.is_some());
    let mut config = rig.config.clone();
    let mut channel = config.agents[0].channels.get("claude").unwrap().clone();
    channel.name = Some("D".into());
    config.agents[0].channels.insert("claude", channel);
    std::fs::write(
        crate::runtime_layout::config_file_path(rig.root.path()),
        serde_yaml::to_string(&config).unwrap(),
    )
    .unwrap();
    assert!(
        publish(&stamp, &watch).await.is_some(),
        "disk-only edit replaced the last validated fallback"
    );
    crate::config_live_reload::install(config);
    assert!(
        publish(&stamp, &watch).await.is_none(),
        "stale fallback input published an old absence"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn s1e_successful_unbound_reads_complete_in_reverse_order_pg() {
    let rig = Rig::new_on(make, 69_182_010, true, false).await;
    let pause = Arc::new(Pause {
        at: 2,
        count: AtomicUsize::new(0),
        entered: Default::default(),
        resume: Default::default(),
    });
    lock(&PAUSES).insert(rig.channel.get(), pause.clone());
    let _pause = PauseGuard(rig.channel.get());
    let (shared, channel) = (rig.shared.clone(), rig.channel);
    let first = tokio::spawn(async move {
        crate::services::discord::turn_presence::activity::reading_now(
            &shared,
            &ProviderKind::Claude,
            channel,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), pause.entered.notified())
        .await
        .unwrap();
    let second = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            crate::services::discord::turn_presence::activity::reading_now(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
            )
        },
        |sample| sample.observed.reason == "superseded",
    )
    .await;
    assert_eq!(second.observed, observed(Activity::Idle, "no_session"));
    assert!(second.publish_if_current(|| ()).await.is_some());
    pause.resume.notify_one();
    let first = first.await.unwrap();
    assert_eq!(first.observed, observed(Activity::Unknown, "superseded"));
    let calls = AtomicUsize::new(0);
    assert!(
        first
            .publish_if_current(|| {
                calls.fetch_add(1, Ordering::SeqCst);
            })
            .await
            .is_none()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(second.publish_if_current(|| ()).await.is_some());
}

#[tokio::test(flavor = "current_thread")]
async fn s1e_marker_change_during_publication_db_await_pg() {
    let rig = Rig::new_on(make, 69_182_012, true, false).await;
    let watch = rig.watch();
    let (answer, stamp) = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            read(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
                watch.clone(),
            )
        },
        |sample| sample.0.reason == "superseded",
    )
    .await;
    assert_eq!(answer, observed(Activity::Idle, "no_session"));
    assert!(publish(&stamp, &watch).await.is_some());
    let pause = Arc::new(Pause {
        at: 2,
        count: AtomicUsize::new(0),
        entered: Default::default(),
        resume: Default::default(),
    });
    lock(&PAUSES).insert(rig.channel.get(), pause.clone());
    let _pause = PauseGuard(rig.channel.get());
    let calls = Arc::new(AtomicUsize::new(0));
    let published = calls.clone();
    let task = tokio::spawn(async move {
        stamp
            .publish(&watch, || published.fetch_add(1, Ordering::SeqCst))
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), pause.entered.notified())
        .await
        .unwrap();
    let marker = marker_path(&rig.name(), "host_kind");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(marker, "process").unwrap();
    pause.resume.notify_one();
    assert!(
        task.await.unwrap().is_none(),
        "publication used files read before its last DB await"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "stale publication callback ran"
    );
}
