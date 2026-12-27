use super::*;
use crate::services::discord::turn_presence::activity::tests::NoticeReaderProbe;
use adk_runtime::services::tui_o::turn_mode::TestConfirmation;

fn install_reader(fake: &Arc<Fake>, reader: &Arc<NoticeReaderProbe>) {
    let reader = reader.clone();
    *lock(&fake.reader) = Some(Arc::new(move |_| reader.read()));
}

fn manual(fake: &Arc<Fake>, channel: u64) -> Supervisor<Fake> {
    let mut inner = Supervisor::new(fake.clone());
    inner.presence(channel);
    inner
}

async fn tick(inner: &Supervisor<Fake>, channel: u64) {
    inner.tick(Instant::now()).await;
    let owner = lock(&inner.channels[&channel])
        .notice
        .clone()
        .expect("an accepted reader observation must install the notice owner");
    owner.settled_for_tests().await;
}

fn successes(fake: &Arc<Fake>) -> usize {
    lock(&fake.notice_ok).len()
}

fn receipt(fake: &Arc<Fake>, channel: u64) -> notice_store::Receipt {
    fake.notice_scope(channel)
        .load()
        .expect("notice store read")
        .expect("successful notice receipt must be durable")
}

async fn initial_failure(inner: &Supervisor<Fake>, reader: &NoticeReaderProbe, channel: u64) {
    tick(inner, channel).await;
    assert_eq!(reader.counts(), (0, 1));
    assert_eq!(reader.run_jobs(), 1);
    tick(inner, channel).await;
    assert_eq!(reader.counts(), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn fresh_reader_supervisor_and_owner_preserve_the_receipt_through_initial_rebuild() {
    let channel = 6_218_712;
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], UNKNOWN);
    *lock(&fake.head) = Some(7);
    let reader = Arc::new(NoticeReaderProbe::new(channel));
    install_reader(&fake, &reader);
    let inner = manual(&fake, channel);
    initial_failure(&inner, &reader, channel).await;
    tokio::time::advance(Duration::from_secs(61)).await;
    tick(&inner, channel).await;
    assert_eq!(successes(&fake), 1);
    let before = receipt(&fake, channel);
    let before_bytes = std::fs::read(fake.notice_scope(channel).path().unwrap()).unwrap();
    let old_owner = Arc::downgrade(lock(&inner.channels[&channel]).notice.as_ref().unwrap());
    drop(inner);
    lock(&PRESENCE).remove(&channel);
    *lock(&fake.reader) = None;
    drop(reader);
    assert!(
        old_owner.upgrade().is_none(),
        "the restart must drop the old in-memory owner"
    );

    let fresh_reader = Arc::new(NoticeReaderProbe::new(channel));
    install_reader(&fake, &fresh_reader);
    let fresh = manual(&fake, channel);
    tick(&fresh, channel).await;
    assert_eq!(fresh_reader.counts(), (0, 1));
    assert_eq!(successes(&fake), 1);
    let loaded_owner = lock(&fresh.channels[&channel]).notice.clone().unwrap();
    assert_eq!(
        loaded_owner.posted_at(),
        Some(before.posted_at),
        "the fresh owner must actually load the receipt"
    );
    assert_eq!(receipt(&fake, channel), before);
    assert_eq!(
        std::fs::read(fake.notice_scope(channel).path().unwrap()).unwrap(),
        before_bytes
    );
    assert_eq!(fresh_reader.run_jobs(), 1);
    tick(&fresh, channel).await;
    assert_eq!(fresh_reader.counts(), (1, 1));
    tokio::time::advance(Duration::from_secs(3661)).await;
    tick(&fresh, channel).await;
    assert_eq!(successes(&fake), 1);
    assert_eq!(receipt(&fake, channel), before);
}
