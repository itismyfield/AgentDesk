use super::*;

fn owner(channel: u64) -> HostedOwner {
    HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "epoch-test".into(),
        channel_id: channel.to_string(),
        logical_key: "epoch-logical".into(),
        owner_node: "test".into(),
        runtime_root: "test".into(),
    }
}

#[tokio::test]
async fn checked_permission_rechecks_clear_and_keeps_sticky_overlap() {
    let owner = owner(812801);
    let launch = Launching::for_launch(&owner).unwrap();
    let checked = launch.scope().check_epoch().unwrap();
    let clear = begin_clear(&owner.provider, &owner.discord_token_hash, 812801);
    assert!(
        checked.begin_effect().is_err(),
        "a completed check is not effect permission"
    );
    assert!(clear.overlapped_startup());
    drop(checked);
    drop(launch);
    clear.wait_idle().await;
    assert!(
        clear.overlapped_startup(),
        "startup completion cannot erase clear overlap"
    );
}

#[tokio::test]
async fn authorized_effect_keeps_clear_waiting_until_io_returns() {
    let owner = owner(812802);
    let launch = Launching::for_launch(&owner).unwrap();
    let scope = launch.scope();
    let permit = scope.check_epoch().unwrap().begin_effect().unwrap();
    scope.finish_start();
    let clear = begin_clear(&owner.provider, &owner.discord_token_hash, 812802);
    assert!(
        clear.overlapped_startup(),
        "an active effect keeps overlap after startup completion"
    );
    let waiting = clear.wait_idle();
    tokio::pin!(waiting);
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(std::future::Future::poll(
            waiting.as_mut(),
            cx
        )))
        .await
        .is_pending()
    );
    drop(permit);
    waiting.await;
}

#[test]
fn scoped_registration_isolated_by_provider_token_and_channel() {
    let owner = owner(812803);
    let launch = Launching::enter(&owner).unwrap();
    let worker = current().unwrap();
    let _other = begin_clear("codex", &owner.discord_token_hash, 812803);
    let _other_token = begin_clear("claude", "another-token", 812803);
    let _other_channel = begin_clear("claude", &owner.discord_token_hash, 812804);
    assert!(worker.check_epoch().is_ok());
    drop(launch);
    assert!(current().is_none());
}

#[test]
fn finished_scope_is_not_reused_for_a_later_launch() {
    let owner = owner(812805);
    let first = Launching::enter(&owner).unwrap();
    first.scope().finish_start();
    let second = Launching::for_launch(&owner).unwrap();
    assert!(!Arc::ptr_eq(&first.scope(), &second.scope()));
    let clear = begin_clear(&owner.provider, &owner.discord_token_hash, 812805);
    assert!(clear.overlapped_startup());
    assert!(Launching::for_launch(&owner).is_err());
}

#[test]
fn recorded_steering_delivers_only_after_channel_clear_ends() {
    let channel = 812806;
    let (sender, receiver) = std::sync::mpsc::channel();
    let clear = begin_clear("antigravity", "epoch-test", channel);
    let send = |message| admit_recorded(channel, || sender.send(message).unwrap());
    assert_eq!(
        send("during").unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(clear);
    send("after").unwrap();
    drop(sender);
    assert_eq!(receiver.into_iter().collect::<Vec<_>>(), ["after"]);
}
