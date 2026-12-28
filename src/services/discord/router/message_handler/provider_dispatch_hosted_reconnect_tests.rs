use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::services::discord::recovery_engine::session_reader::{
    reconnect_counts, reconnect_restarted_sessions_with_shared,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::{HostKind, hosted_turn_launch::tests::Rig};
use crate::services::tui_prompt_dedupe as dedupe;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_reconnects_a_running_core_session_and_retires_an_ended_one_pg() {
    for (kind, channel) in [(HostKind::HerdrCore, 75832301), (HostKind::Rex, 75832302)] {
        let rig = Rig::start(kind, ProviderKind::Claude, channel).await;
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
                reconnect_restarted_sessions_with_shared(&shared, &ProviderKind::Claude)
            });
            dedupe::admitted_hosted_source_at(channel, logical, nonce)
        };
        assert!(restart(), "{kind:?}: {:?}", reconnect_counts());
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resend_after_host_change_thread_socket_pg() {
    resend_after_exit(
        ProviderKind::Claude,
        HostKind::HerdrCore,
        75832320,
        Some(75832321),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resend_after_host_change_removed_engine_pg() {
    resend_after_exit(ProviderKind::Claude, HostKind::Rex, 75832322, None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resend_after_move_pending_codex_pg() {
    resend_after_exit(ProviderKind::Codex, HostKind::HerdrCore, 75832323, None).await;
}

async fn resend_after_exit(
    provider: ProviderKind,
    old: HostKind,
    channel: u64,
    parent: Option<u64>,
) {
    use crate::config::session_hosts::force_config_for_test;
    use crate::services::session_host::hosted_turn_launch::tests::NODE;
    use crate::services::session_host::registry::session_core_rig_tests::{FakeCore, boot_config};
    use crate::services::turn_host::{for_turn, recheck_cold_dispatch};

    let pending = provider == ProviderKind::Codex;
    let mut rig = Rig::open(old, provider, channel, parent).await;
    let _writer = rig.ready_writer();
    rig.answers();
    if pending {
        rig.stop_before_the_prompt(old);
    } else {
        rig.turn().unwrap();
    }
    rig.prompt = "다시 보낸 글";
    let next = FakeCore::start(HostKind::HerdrCore);
    next.world().pid = Some(std::process::id());
    rig.answers_on(&next);
    let mut cores = vec![&next];
    if parent.is_some() {
        cores.push(rig.core(HostKind::Rex));
    }
    let registered = parent.unwrap_or(channel).to_string();
    let config = boot_config((NODE, &registered, &rig.provider), next.kind(), &cores);
    let _changed = force_config_for_test(&config);
    let shared = shared_for(&rig);
    let reconnect = || {
        tokio::task::block_in_place(|| {
            reconnect_restarted_sessions_with_shared(&shared, &rig.provider)
        })
    };
    reconnect();
    assert!(rig.turn().is_err());
    assert!(next.world().sessions.is_empty());
    let prior = rig.core(old);
    assert!(prior.world().sessions[0].live);
    prior.world().sessions[0].end(Some(0));
    prior.world().down = true;
    reconnect();
    assert!(rig.turn().is_err());
    prior.world().down = false;
    reconnect();
    assert_eq!(rig.record().state, HostedState::Retired);
    let pool = Some(&rig.pool);
    let key = rig.session_key();
    let host = for_turn(pool, &rig.provider, channel, Some(&key)).await;
    let current = recheck_cold_dispatch(&host, pool, &rig.provider, channel, Some(&key)).await;
    assert_eq!(rig.turn(), Ok(()), "{host:?}");
    assert!(current, "{host:?}");
    assert_eq!(prior.world().sessions[0].typed.len(), usize::from(!pending));
    assert_eq!(next.world().sessions[0].typed, [rig.prompt]);
}

fn fresh_launch(rig: &Rig, old: &str, forced: bool) {
    if forced {
        rig.turn_selecting(old).unwrap();
    } else {
        rig.turn().unwrap();
    }
    let fresh = rig.conversation();
    assert_ne!(fresh, old);
    let path = crate::services::session_host::session_temp_path(
        &rig.record().owner.logical_key,
        crate::services::tmux_common::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT,
    );
    let world = rig.core(HostKind::HerdrCore).world();
    let command = world.sessions.last().unwrap().argv[2].as_str().unwrap();
    assert!(command.contains(&path));
    let script = std::fs::read_to_string(path).unwrap();
    assert!(script.contains(&format!("'--session-id' '{fresh}'")));
    assert!(!script.contains("'--resume'"));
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
    use crate::services::discord::{mailbox_clear_channel, queue_io::resume_intent};
    let hc = HostKind::HerdrCore;
    let rig = Rig::start(hc, ProviderKind::Codex, 75832305).await;
    rig.answers();
    rig.turn().unwrap();
    let original = rig.conversation();
    let channel = poise::serenity_prelude::ChannelId::new(rig.channel);
    let shared = shared_for(&rig);
    resume_intent::record_hosted(&shared, channel, &rig.record(), original.clone(), None)
        .await
        .unwrap();
    rig.end(hc);
    assert!(
        resume_intent::hosted_resume(&shared, channel)
            .await
            .unwrap()
            .is_some()
    );
    mailbox_clear_channel(&shared, &shared.provider, channel).await;
    assert!(
        resume_intent::hosted_resume(&shared, channel)
            .await
            .unwrap()
            .is_none()
    );
    rig.turn().unwrap();
    assert_ne!(rig.conversation(), original);
}

#[test]
fn a_restart_holds_input_until_the_same_core_is_readable_then_prompts_once_pg() {
    use crate::services::discord::recovery_engine::session_reader::first_input_hold;
    use crate::services::session_host::hosted_turn_launch::tests::NODE;

    async fn check(rig: Rig, kind: HostKind) {
        let channel = rig.channel;
        rig.answers();
        rig.turn().unwrap();
        let record = rig.record();
        let logical = &record.owner.logical_key;
        let nonce = &record.execution_nonce;
        dedupe::release_hosted_execution(logical, nonce);
        dedupe::binding_events::forget_channel_for_tests(channel);
        let mut shared = shared_for(&rig);
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 1;
        let reconnect = || {
            tokio::task::block_in_place(|| {
                reconnect_restarted_sessions_with_shared(&shared, &rig.provider)
            })
        };
        let id = poise::serenity_prelude::ChannelId::new(channel);
        let core = rig.core(kind);
        core.world().down = true;
        reconnect();
        assert!(!dedupe::admitted_hosted_source_at(channel, logical, nonce));
        assert!(
            first_input_hold(&shared, &rig.provider, id, None)
                .await
                .is_some(),
            "{kind:?}"
        );
        assert_eq!(rig.record().state, HostedState::Bound);
        assert_eq!(core.world().sessions[0].typed.len(), 1);
        core.world().down = false;
        reconnect();
        assert!(
            dedupe::admitted_hosted_source_at(channel, logical, nonce),
            "{kind:?}: {:?}",
            reconnect_counts()
        );
        let held = shared.session_transition_locks.acquire(id).await.unwrap();
        let mut waits = std::pin::pin!(first_input_hold(&shared, &rig.provider, id, None));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(500), waits.as_mut())
                .await
                .is_err()
        );
        drop(held);
        assert!(waits.await.is_none());
        rig.turn().unwrap();
        assert_eq!(&rig.record().execution_nonce, nonce);
        let world = core.world();
        assert_eq!(world.sessions.len(), 1);
        assert_eq!(world.sessions[0].typed.len(), 2);
    }

    for (kind, channel) in [(HostKind::HerdrCore, 75832306), (HostKind::Rex, 75832307)] {
        let mut runtime = tokio::runtime::Builder::new_multi_thread();
        runtime.worker_threads(2).enable_all();
        let setup = runtime.build().unwrap();
        let rig = setup.block_on(Rig::start(kind, ProviderKind::Claude, channel));
        let install = rig
            .core(kind)
            .thread_installer((NODE, &channel.to_string(), &rig.provider), &[]);
        runtime
            .on_thread_start(install)
            .build()
            .unwrap()
            .block_on(check(rig, kind));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_restart_row_cannot_leave_its_nonce_admitted_pg() {
    use crate::services::discord::recovery_engine::hosted_attach::HostedSourceAttach;
    use crate::services::discord::recovery_engine::hosted_attach::attach_restarted_hosted_source;
    let channel = 75832308;
    let rig = Rig::start(HostKind::HerdrCore, ProviderKind::Claude, channel).await;
    rig.answers();
    rig.turn().unwrap();
    let record = rig.record();
    let logical = &record.owner.logical_key;
    let nonce = &record.execution_nonce;
    dedupe::release_hosted_execution(logical, nonce);
    dedupe::binding_events::forget_channel_for_tests(channel);
    let mut shared = shared_for(&rig);
    let data = Arc::get_mut(&mut shared).unwrap();
    data.restart.current_generation = 1;
    data.router_ports.attach_restarted_hosted_source = |pool, row, channel, reader| {
        Box::pin(async move {
            let attached = attach_restarted_hosted_source(pool, row, channel, reader).await;
            assert!(matches!(
                attached,
                HostedSourceAttach::Published { bound: true, .. }
            ));
            sqlx::query("UPDATE sessions SET hosted_execution = NULL WHERE id = $1")
                .bind(row.session_id())
                .execute(pool)
                .await
                .unwrap();
            attached
        })
    };
    tokio::task::block_in_place(|| {
        reconnect_restarted_sessions_with_shared(&shared, &rig.provider)
    });
    assert_eq!(reconnect_counts().withheld, 1);
    assert!(!dedupe::admitted_hosted_source_at(channel, logical, nonce));
    assert_eq!(
        dedupe::hosted_listing(logical),
        Some((nonce.clone(), false))
    );
    assert!(dedupe::runtime_binding_for_tmux_session(logical).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_pending_clear_is_bound_only_for_its_admitted_nonce_pg() {
    use crate::services::discord::turn_presence::activity::admitted_session;
    let kind = HostKind::HerdrCore;
    let channel = 75832319;
    let rig = Rig::start(kind, ProviderKind::Claude, channel).await;
    rig.answers();
    rig.turn().unwrap();
    let record = rig.record();
    let logical = &record.owner.logical_key;
    let nonce = &record.execution_nonce;
    rig.pending_claude_clear(kind);
    dedupe::release_hosted_execution(logical, nonce);
    dedupe::binding_events::forget_channel_for_tests(channel);
    let mut shared = shared_for(&rig);
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 1;
    let id = poise::serenity_prelude::ChannelId::new(channel);
    let admitted = || admitted_session(&shared, &rig.provider, id);
    tokio::task::block_in_place(|| {
        reconnect_restarted_sessions_with_shared(&shared, &rig.provider)
    });
    let counts = reconnect_counts();
    assert_eq!((counts.published, counts.withheld), (1, 0));
    assert!(!dedupe::admitted_hosted_source_at(channel, logical, nonce));
    assert_eq!(admitted().await.as_ref(), Some(logical));
    dedupe::withhold_hosted_execution(logical, Some(nonce));
    assert_eq!(admitted().await, None);
}
