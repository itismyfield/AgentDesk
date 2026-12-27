use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::services::discord::recovery_engine::session_reader::reconnect_restarted_sessions_forced;
use crate::services::provider::ProviderKind;
use crate::services::session_host::{HostKind, hosted_turn_launch::tests::Rig};
use crate::services::tui_prompt_dedupe as dedupe;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_reconnects_a_running_core_session_and_retires_an_ended_one_pg() {
    for (kind, channel) in [(HostKind::HerdrCore, 75832301), (HostKind::Rex, 75832302)] {
        let rig = Rig::start(kind, ProviderKind::Claude, channel).await;
        let _writer = rig.ready_writer();
        rig.answers();
        rig.turn().unwrap();
        let record = rig.record();
        let logical = &record.owner.logical_key;
        let nonce = &record.execution_nonce;
        let restart = || {
            dedupe::release_hosted_execution(logical, nonce);
            dedupe::binding_events::forget_channel_for_tests(channel);
            let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(
                Some(rig.pool.clone()),
            );
            let runtime = Arc::get_mut(&mut shared).unwrap();
            runtime.token_hash = record.owner.discord_token_hash.clone();
            runtime.restart.current_generation = 1;
            tokio::task::block_in_place(|| {
                reconnect_restarted_sessions_forced(&shared, &ProviderKind::Claude)
            });
            dedupe::admitted_hosted_source_at(channel, logical, nonce)
        };
        assert!(restart(), "{kind:?}");
        assert_eq!(rig.record().state, HostedState::Bound);
        rig.core(kind).world().sessions[0].end(Some(0));
        assert!(!restart(), "{kind:?}");
        assert_eq!(rig.record().state, HostedState::Retired);
        assert_eq!(rig.core(kind).world().sessions[0].typed.len(), 1);
    }
}

fn shared_for(rig: &Rig) -> Arc<crate::services::discord::SharedData> {
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(rig.pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.token_hash = rig.record().owner.discord_token_hash;
    data.provider = rig.provider.clone();
    shared
}

fn fresh_launch(rig: &Rig, old: &str, forced: bool) {
    if forced {
        rig.turn_selecting(old).unwrap();
    } else {
        rig.turn().unwrap();
    }
    let fresh = rig.conversation();
    assert_ne!(fresh, old);
    let world = rig.core(HostKind::HerdrCore).world();
    let path = crate::services::session_host::session_temp_path(
        &rig.record().owner.logical_key,
        crate::services::tmux_common::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT,
    );
    let script = std::fs::read_to_string(&path).unwrap();
    assert!(
        world.sessions.last().unwrap().argv[2]
            .as_str()
            .unwrap()
            .contains(path.as_str())
    );
    assert!(script.contains("--session-id") && script.contains(&fresh));
    assert!(!script.contains("--resume"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forced_old_original_cannot_bypass_the_clear_fence_pg() {
    let hc = HostKind::HerdrCore;
    let rig = Rig::start(hc, ProviderKind::Claude, 75832303).await;
    rig.answers();
    rig.turn().unwrap();
    let old = rig.conversation();
    rig.end(hc);
    assert!(
        rig.row()
            .set_resume_fence_pg(&rig.pool, None)
            .await
            .unwrap()
    );
    fresh_launch(&rig, &old, true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn actual_slash_clear_and_restarted_runtime_produce_fresh_launch_argv_pg() {
    use crate::db::dispatched_sessions::provider_resume_fence;
    use crate::services::discord::host_defer_gate::tests::map_channel;
    let hc = HostKind::HerdrCore;
    let rig = Rig::start(hc, ProviderKind::Claude, 75832304).await;
    rig.answers();
    rig.turn().unwrap();
    let old = rig.conversation();
    rig.end(hc);
    let channel = poise::serenity_prelude::ChannelId::new(rig.channel);
    let shared = shared_for(&rig);
    let name = rig.channel.to_string();
    map_channel(&shared, channel, &name).await;
    crate::services::discord::commands::slash_clear_for_test(
        shared.clone(),
        ProviderKind::Claude,
        channel,
    )
    .await;
    assert!(shared.core.lock().await.sessions[&channel].cleared);
    drop(shared);
    dedupe::binding_events::forget_channel_for_tests(rig.channel);
    let restarted = shared_for(&rig);
    map_channel(&restarted, channel, &name).await;
    assert!(!restarted.core.lock().await.sessions[&channel].cleared);
    assert!(
        provider_resume_fence::load_for_owner_pg(&rig.pool, &rig.record().owner)
            .await
            .unwrap()
            .is_some()
    );
    fresh_launch(&rig, &old, false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clear_after_retirement_cancels_the_unlaunched_settings_resume_pg() {
    use crate::services::discord::{commands::effort_restart::intent, mailbox_clear_channel};
    let hc = HostKind::HerdrCore;
    let rig = Rig::start(hc, ProviderKind::Codex, 75832305).await;
    rig.answers();
    rig.turn().unwrap();
    let original = rig.conversation();
    let channel = poise::serenity_prelude::ChannelId::new(rig.channel);
    let shared = shared_for(&rig);
    intent::record_hosted(&shared, channel, &rig.record(), original.clone(), None)
        .await
        .unwrap();
    rig.end(hc);
    assert!(
        intent::hosted_resume(&shared, channel)
            .await
            .unwrap()
            .is_some()
    );
    mailbox_clear_channel(&shared, &shared.provider, channel).await;
    assert!(
        intent::hosted_resume(&shared, channel)
            .await
            .unwrap()
            .is_none()
    );
    rig.turn().unwrap();
    assert_ne!(rig.conversation(), original);
}
