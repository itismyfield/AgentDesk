use super::*;

#[tokio::test(flavor = "current_thread")]
async fn a2_read_awaiting_final_publication_does_not_reuse_old_membership_pg() {
    use crate::services::discord::queue_dispatch::kickoff::install_owner_race_pause;

    let fixture = Fixture::connect_and_migrate_fixture(69_184_131).await;
    let rig = &fixture.rig;
    fixture.claim(1, rig.channel).await;
    assert_eq!(
        reading_now(&rig.shared, &ProviderKind::Claude, rig.channel)
            .await
            .observed,
        observed(Activity::Unknown, "session_identity_unresolved"),
    );
    fixture.release(1).await;
    let (entered, resume) =
        install_owner_race_pause(rig.channel, "activity_before_final_publication");
    let shared = rig.shared.clone();
    let channel = rig.channel;
    let task = tokio::spawn(async move {
        reading_now(&shared, &ProviderKind::Claude, channel)
            .await
            .observed
    });
    tokio::time::timeout(Duration::from_secs(18), entered.notified())
        .await
        .unwrap();
    fixture.register_another_runtime(1).await;
    fixture.claim(1, rig.channel).await;
    resume.notify_one();
    let stale = tokio::time::timeout(Duration::from_secs(18), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stale, observed(Activity::Unknown, "superseded"));
    assert_eq!(
        reading_now(&rig.shared, &ProviderKind::Claude, rig.channel)
            .await
            .observed,
        observed(Activity::Unknown, "session_identity_unresolved"),
    );
    fixture.release(1).await;
    assert_eq!(
        reading_now(&rig.shared, &ProviderKind::Claude, rig.channel)
            .await
            .observed,
        observed(Activity::Idle, "no_session"),
    );
}
