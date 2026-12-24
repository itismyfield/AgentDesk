use std::process::{Command, Stdio};

use crate::services::discord::host_teardown_fixture_test_host::runtime;
use crate::services::discord::host_teardown_gate::test_support::{
    Stored, busy_turn, channel_key, mailbox_turn_active, nameless_turn, seed, turn_kept,
};
use crate::services::process::reaping::CommandReapExt;
use crate::services::provider::ProviderKind;
use crate::services::provider::cancel_token_cleanup::executor::with_real_pid_kill;
use crate::services::turn_lifecycle::*;
use poise::serenity_prelude::ChannelId;

#[test]
fn force_kill_stops_a_turn_only_after_the_host_guard_admits_it_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build().unwrap();
    with_real_pid_kill(|| runtime.block_on(admitted_force_kills()));
}

async fn admitted_force_kills() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (shared, registry) = runtime(&pool).await;
    let kill = async |channel, tmux_name| {
        let target = TurnLifecycleTarget {
            provider: Some(ProviderKind::Claude),
            channel_id: Some(channel),
            tmux_name,
        };
        let registry = Some(registry.as_ref());
        let verdict = force_kill_verdict(registry, &target, None).await;
        force_kill_turn_with_verdict(registry, verdict, "p4a host guard", "p4a").await
    };
    for (n, stored) in Stored::ALL.into_iter().enumerate() {
        let channel = ChannelId::new(1_479_671_299_501_000_000 + n as u64);
        let name = format!("AgentDesk-claude-p4a-kill-{n}");
        let key = channel_key(&shared, &name);
        seed(&pool, &key, &name, channel.get(), stored).await;
        let token = busy_turn(&shared, channel, &name).await;
        assert!(kill(channel, name).await.host_guard_kept(), "{stored:?}");
        assert!(turn_kept(&shared, channel, &token).await, "{stored:?}");
    }

    let channel = ChannelId::new(1_479_671_299_668_000_000);
    let token = nameless_turn(&shared, channel).await;
    let unverified = kill(channel, String::new()).await;
    assert!(unverified.host_guard_kept(), "no child was captured");
    assert!(mailbox_turn_active(&shared, channel).await);
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn_reaping()
        .unwrap();
    token.store_child_pid(child.id());
    let killed = kill(channel, String::new()).await;
    assert!(!killed.host_guard_kept(), "{killed:?}");
    assert_eq!(killed.mailbox_foreground_free, Some(true));
    assert!(!mailbox_turn_active(&shared, channel).await);
    let exited = child.wait().unwrap();
    assert!(!exited.success(), "the verified child was killed");
    pool.close().await;
    db.drop().await;
}
