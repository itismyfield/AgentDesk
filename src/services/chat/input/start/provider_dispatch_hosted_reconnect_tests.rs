use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::recovery::session_reader::{
    reconnect_counts, reconnect_restarted_sessions_with_shared,
};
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
            let _shared = restarted(&rig);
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

fn shared_for(rig: &Rig) -> Arc<crate::services::chat::SharedData> {
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
            rig.pool.clone(),
        ));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.token_hash = rig.record().owner.discord_token_hash;
    data.provider = rig.provider.clone();
    shared
}

fn restarted(rig: &Rig) -> Arc<crate::services::chat::SharedData> {
    let record = rig.record();
    dedupe::release_hosted_execution(&record.owner.logical_key, &record.execution_nonce);
    dedupe::binding_events::forget_channel_for_tests(rig.channel);
    let mut shared = shared_for(rig);
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 1;
    tokio::task::block_in_place(|| {
        reconnect_restarted_sessions_with_shared(&shared, &rig.provider)
    });
    shared
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attached_thread_keeps_its_conversation_after_restart_pg() {
    use super::intake_turn::Selection;
    use super::unverified_thread_resume::tests::selector_api;
    use crate::services::chat::{adk_session, local_api};
    use crate::services::session_host::hosted_turn_launch::tests::{NODE, bind_resume, everywhere};
    use crate::services::session_host::terminal_switch::restore_choices;
    use crate::test_support::wait::{WAIT_CAP, poll_within};
    let http = Arc::new(super::serenity::Http::new("fixture"));
    let parent = (ChannelId::new(1141400), Some("parent".into()));
    let folder = tempfile::tempdir().unwrap();
    for ended in [false, true] {
        for (kind, provider, channel) in everywhere(if ended { 1141490 } else { 1141480 }) {
            let (mut rig, _, _writer) = bind_resume::outside(provider.clone(), kind, channel).await;
            let _node = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "AGENTDESK_INSTANCE_ID",
                NODE.as_ref(),
            );
            rig.turn().unwrap();
            let record = rig.record();
            if ended {
                if provider == ProviderKind::Codex {
                    use crate::services::codex::hosted_turn::restart_intent::capture;
                    poll_within(
                        async || capture(channel, Ok(&record), "restart".into()),
                        WAIT_CAP,
                        "first reply captured",
                    )
                    .await
                    .unwrap();
                }
                rig.core(kind).world().sessions[0].end(Some(0));
            }
            restore_choices(&rig.pool).await.unwrap();
            let shared = restarted(&rig);
            let id = ChannelId::new(channel);
            let target = (id, (!ended).then_some(&parent));
            let hash = shared.token_hash.as_str();
            let context = (shared.pg_pool.as_ref(), &provider, hash);
            if !ended {
                use crate::db::dispatched_sessions::load_provider_session_ids_pg;
                let key = rig.session_key();
                let ids = load_provider_session_ids_pg(&rig.pool, &key, Some(provider.as_str()))
                    .await
                    .unwrap()
                    .unwrap();
                let other = folder.path().to_str().unwrap();
                let text = channel.to_string();
                let owner = (&provider, text.as_str(), hash);
                let hosted = serde_json::to_value(&record).unwrap();
                let write =
                    ids.save_hosted_cwd_pg(&rig.pool, (ids.id, &key), owner, &hosted, other);
                assert_eq!(write.await.unwrap().rows_affected(), 0);
                let write = ids.save_channel_cwd_pg(&rig.pool, &provider, &text, other);
                assert_eq!(write.await.unwrap().rows_affected(), 0);
            }
            let thread = Selection::thread(context, id, target.1).await.unwrap();
            let state = (None, false, folder.path().display().to_string());
            let ctx = (
                &crate::services::chat::outbound::channel::turn_io(&http),
                &shared,
                &provider,
            );
            let session = Selection::settle(ctx, target, thread, state, "restart", None).await;
            let (port, server) = selector_api(&rig.pool).await;
            let key = rig.session_key();
            let fetch = adk_session::fetch_provider_session_id(&key, &provider, port);
            let selected = local_api::with_scoped_for_tests(port, None, fetch).await;
            server.abort();
            rig.prompt = "두 번째 질문";
            let cancel = Arc::new(super::CancelToken::new());
            let delivered = rig.turn_at(cancel, selected.as_deref(), &session.path);
            assert_eq!(delivered, Ok(()), "{kind:?} {provider:?} ended={ended}");
            let world = rig.core(kind).world();
            let last = world.sessions.last().unwrap();
            assert_eq!(
                last.conversation,
                bind_resume::ID,
                "{kind:?} {provider:?} ended={ended}"
            );
            assert_eq!(last.cwd, world.sessions[0].cwd);
            assert_eq!(world.sessions.len(), 1 + usize::from(ended));
            assert_eq!(last.typed.last().unwrap().trim(), rig.prompt);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_headless_input_reaches_the_live_thread_after_restart_pg() {
    use super::unverified_thread_resume::tests::selector_api;
    use crate::services::chat::{
        self,
        queue::input_owner::{
            admission::{Admission, admit_with_context},
            ingress,
            start::{self, HeadlessProvenance},
        },
        terminal::relay_e2e::discord_mock,
    };
    use crate::services::session_host::hosted_turn_launch::tests::{NODE, bind_resume};
    use crate::services::session_host::terminal_switch::restore_choices;
    use crate::services::tui_o::ownership;

    if !chat::admin_host_guard::tests::api_child(concat!(
        module_path!(),
        "::first_headless_input_reaches_the_live_thread_after_restart_pg"
    )) {
        return;
    }
    let (provider, kind) = (ProviderKind::Claude, HostKind::HerdrCore);
    let (parent, thread) = (ChannelId::new(1141400), ChannelId::new(1141478));
    let (rig, _, _writer) = bind_resume::outside(provider.clone(), kind, thread.get()).await;
    let _node = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        NODE.as_ref(),
    );
    rig.turn().unwrap();
    let before = rig.record();
    assert_eq!(before.state, HostedState::Bound);
    let (port, api) = selector_api(&rig.pool).await;
    chat::local_api::init(port, None);
    restore_choices(&rig.pool).await.unwrap();
    let shared = restarted(&rig);
    let root = crate::config::runtime_root().unwrap();
    chat::finish::native_prepare::fixtures::activate(&shared, &root);
    ownership::gate(provider.as_str()).acquired();
    chat::agy_delivery::record_custody_scan(&root, [thread.get()]);
    chat::bot_runtime::mark_reconcile_complete(&shared);

    let mock = discord_mock::DiscordMockState::new();
    mock.allow_guild_channel(parent.get(), "parent");
    mock.add_thread(thread.get(), parent.get());
    let (proxy, gateway, discord) = discord_mock::start(mock).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    shared
        .http
        .gateway
        .set(chat::outbound::bot_http::connection(ctx))
        .unwrap();
    shared.http.cached_bot_token.set("fixture".into()).unwrap();
    {
        let mut settings = shared.settings.write().await;
        settings.provider = provider.clone();
        settings.allowed_channel_ids = vec![parent.get()];
    }

    assert_eq!(ingress::adopt(&shared, &provider, thread).await, Ok(true));
    let mailbox = shared.mailbox(thread);
    let prompt = "first input after reconnect";
    let turn = crate::db::turns::discord_turn_id(thread.get(), 100_000_001_141_478);
    let hint = chat::session_runtime::synthetic_thread_channel_name("parent", thread);
    let mut context = HeadlessProvenance {
        owner: (7, "fixture"),
        source: None,
        metadata: Some(serde_json::json!({"parent_channel_id": parent.to_string()})),
        channel_hint: Some(&hint),
        dm: Some(false),
    }
    .json(&turn);
    let (input, ticket) = start::original(&mailbox, (&turn, thread.get(), prompt), &mut context)
        .await
        .unwrap();
    let admitted = admit_with_context(&mailbox, &input, ticket, context).await;
    assert!(matches!(admitted, Admission::Accepted(_)), "{admitted:?}");
    let front = mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            assert!(owner.grant_front(&front)?);
            Ok(front)
        })
        .await
        .unwrap();
    assert!(
        chat::adk_session::turn_session_key(&shared, thread, &provider)
            .await
            .is_none()
    );
    let handoff = super::start_idle_for_test(shared, thread, front);
    let first = tokio::task::block_in_place(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .on_thread_start(rig.thread_installer())
            .build()
            .unwrap();
        let limit = std::time::Duration::from_secs(10);
        let first =
            runtime.block_on(async { tokio::time::timeout(limit, Box::pin(handoff)).await });
        runtime.shutdown_background();
        first
    });
    discord.abort();
    api.abort();
    assert_eq!(
        first
            .expect("first handoff timed out")
            .map_err(String::from),
        Ok(())
    );
    assert_eq!(rig.record().execution_nonce, before.execution_nonce);
    let world = rig.core(kind).world();
    assert_eq!(world.sessions.len(), 1);
    let live = &world.sessions[0];
    assert_eq!(live.conversation, bind_resume::ID);
    assert_eq!(live.typed.len(), 2);
    assert_eq!(live.typed[1].matches(prompt).count(), 1);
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
    use crate::services::chat::host_defer_gate::tests::map_channel;
    let hc = HostKind::HerdrCore;
    let rig = Rig::start(hc, ProviderKind::Claude, 75832304).await;
    rig.answers();
    rig.turn().unwrap();
    let old = rig.conversation();
    rig.end(hc);
    let channel = ChannelId::new(rig.channel);
    let shared = shared_for(&rig);
    let name = rig.channel.to_string();
    map_channel(&shared, channel, &name).await;
    let data = crate::services::chat::Data {
        shared: shared.clone(),
        token: String::new(),
        provider: ProviderKind::Claude,
    };
    let http = std::sync::Arc::new(poise::serenity_prelude::Http::new(""));
    let io = crate::services::chat::outbound::channel::turn_io(&http);
    let cleared = crate::services::chat::actions::ClearCommand::Slash(60163003)
        .clear_all(&io, &data, channel, 42.into(), false)
        .await
        .unwrap();
    assert!(cleared.reply().contains("초기화"));
    drop(data);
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
    use crate::services::chat::{mailbox_clear_channel, queue::resume_intent};
    let hc = HostKind::HerdrCore;
    let rig = Rig::start(hc, ProviderKind::Codex, 75832305).await;
    rig.answers();
    rig.turn().unwrap();
    let original = rig.conversation();
    let channel = ChannelId::new(rig.channel);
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
    use crate::services::chat::recovery::session_reader::first_input_waits;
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
        let id = ChannelId::new(channel);
        let core = rig.core(kind);
        core.world().down = true;
        reconnect();
        assert!(!dedupe::admitted_hosted_source_at(channel, logical, nonce));
        assert!(
            first_input_waits(&shared, &rig.provider, id).await,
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
        let mut waits = std::pin::pin!(first_input_waits(&shared, &rig.provider, id));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(500), waits.as_mut())
                .await
                .is_err()
        );
        drop(held);
        assert!(!waits.await);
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
    use crate::services::chat::recovery::hosted_attach::HostedSourceAttach;
    use crate::services::chat::recovery::hosted_attach::attach_restarted_hosted_source;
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
    data.attach_restarted_hosted_source = Some(|pool, row, channel, reader| {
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
    });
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
    use crate::services::chat::watch::activity::admitted_session;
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
    let id = ChannelId::new(channel);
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
