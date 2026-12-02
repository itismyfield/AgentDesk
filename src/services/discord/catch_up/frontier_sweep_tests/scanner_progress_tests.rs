use super::*;
use crate::services::discord::catch_up::scan_progress::{self as progress, Origin};

#[tokio::test(flavor = "current_thread")]
async fn phase1_open_retry_pages_past_terminal_noise_to_new_inputs() {
    let fx = Fixture::new().await;
    let channel = ChannelId::new(8_006_001);
    let (before, open, fresh) = (id(1, 700), id(2, 200), id(100, 30));
    fx.seed_checkpoint(channel, before);
    fx.queue(channel, open).await;
    let mut history = vec![human(channel, open)];
    history.extend((3..100).map(|seq| {
        let mid = id(seq, 200 - seq);
        if seq % 2 == 0 {
            own_reply(channel, mid)
        } else {
            foreign_bot(channel, mid)
        }
    }));
    history.push(human(channel, fresh));
    history.extend((101..125).map(|seq| own_reply(channel, id(seq, 20))));
    let api = StrictApi::new(&fx.shared).with_history(channel, history);
    fx.sweep(&api).await;
    assert!(accepted(&api).is_empty(), "B is outside both initial pages");
    for _ in 0..2 {
        fx.retry_sweep(&api, channel).await;
    }
    assert_eq!(accepted(&api), [fresh.get()], "B is recovered only once");
    let fetches = api.fetch_log();
    assert!(
        fetches.iter().any(|(_, request, ids)| {
            matches!(request.cursor, Some(CatchUpFetchCursor::After(after)) if after > open.get())
                && ids.contains(&fresh.get())
        }),
        "the After query advances beyond the Open's first page"
    );
    assert_eq!(progress::read(&fx.provider, channel), Some(before.get()));
    assert!(fx.pending(channel).unwrap().checkpoint < open.get());
    assert_eq!(
        fetches
            .iter()
            .filter(|(_, request, ids)| { request.cursor.is_some() && ids.contains(&open.get()) })
            .count(),
        3,
        "each sweep rereads Open once through its retry cursor"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn i7441_upgrade_does_not_seed_scanner_from_legacy_intake() {
    let fx = Fixture::new().await;
    let channel = ChannelId::new(7_441_110);
    let (before, missed, intake) = (id(1, 700), id(2, 60), id(3, 30));
    write_role_map(fx.root.path(), &fx.provider, channel);
    let path = checkpoint_path(fx.root.path(), &fx.provider, channel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, intake.to_string()).unwrap();
    fx.shared.last_message_ids.insert(channel, intake.get());
    let api = StrictApi::new(&fx.shared).with_history(
        channel,
        vec![own_reply(channel, before), human(channel, missed)],
    );
    fx.sweep(&api).await;
    assert_phase1_read(&api, CatchUpFetchRequest::new(50), &[before, missed]);
    assert_eq!(accepted(&api), vec![missed.get()]);
    assert_eq!(progress::read(&fx.provider, channel), Some(missed.get()));
}

fn saved_after(root: &std::path::Path, provider: &ProviderKind, channel: ChannelId) -> u64 {
    let path = checkpoint_path(root, provider, channel).with_extension("sweep.json");
    serde_json::from_slice::<serde_json::Value>(
        &std::fs::read(path).expect("scanner progress must persist"),
    )
    .unwrap()["after"]
        .as_u64()
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn i7441_scanner_progress_survives_restart_and_newer_intake_checkpoint() {
    let fx = Fixture::new().await;
    let channel = ChannelId::new(7_441_100);
    let old = id(1, 700);
    write_role_map(fx.root.path(), &fx.provider, channel);
    let api = StrictApi::new(&fx.shared).with_history(channel, vec![own_reply(channel, old)]);
    fx.sweep(&api).await;
    assert_eq!(
        saved_after(fx.root.path(), &fx.provider, channel),
        old.get()
    );
    // Windows timestamp updates require a writable file handle.
    std::fs::OpenOptions::new()
        .write(true)
        .open(checkpoint_path(fx.root.path(), &fx.provider, channel))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(601))
        .unwrap();
    let fresh = id(2, 30);
    let shared = discord::make_shared_data_for_tests();
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }
    // Intake advanced its checkpoint but lost the input before queue commit or admission.
    shared.last_message_ids.insert(channel, fresh.get());
    let api = StrictApi::new(&shared).with_history(
        channel,
        vec![own_reply(channel, old), human(channel, fresh)],
    );
    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &fx.provider)).await;
    assert_phase1_read(&api, after(old), &[fresh]);
    assert_eq!(accepted(&api), vec![fresh.get()]);
}
