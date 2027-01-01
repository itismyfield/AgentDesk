use std::collections::HashMap;

use tokio::task::block_in_place;

use super::super::hosted_turn_launch::tests::Rig;
use super::super::model::CreateSpec;
use super::super::surface_policy::{Relation, force_relation_for_test, note_provider_live};
use super::super::terminal_choice::{note_live, saved_mode};
use super::super::thread_host::{begin_move, end_switch};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::db::dispatched_sessions::hosted_execution::http_force::clear_after_retirement_pg;
use crate::db::postgres::shared_config::Setting;
use crate::domain::provider::naming::build_hosted_session_name;
use crate::services::codex::hosted_turn::restart_intent::moved_conversation;
use crate::services::runtime_store::channel_prefs::{
    change_surface, choose_next, end_asked_move, end_terminal_move, settle_move,
};

const PROVIDERS: [ProviderKind; 2] = [ProviderKind::Claude, ProviderKind::Codex];

async fn moving(rig: &Rig, engine: &str) -> Moving {
    let conversation = Some(rig.conversation());
    let at = (Some(&rig.pool), &rig.provider, rig.channel);
    let switch = Switch::admit(at, engine, conversation, false).await;
    let switch = switch.unwrap_or_else(|why| panic!("{why}"));
    let record = rig.record();
    let resume = moved_conversation(&record, "restart-operation".into()).unwrap();
    switch.begin(resume).await.unwrap()
}

async fn moved(rig: &Rig, engine: &str) -> Arc<Outcome> {
    let moving = moving(rig, engine).await;
    let outcome = moving.0.outcome.clone();
    rig.end(HostKind::from_persisted(&rig.record().location.unwrap().host).unwrap());
    moving.settle(true).await;
    outcome
}

fn told(switch: Arc<Outcome>) -> Option<String> {
    switch.waiting.store(true, Ordering::Release);
    block_in_place(|| {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_time().start_paused(true).build().unwrap();
        runtime.block_on(switch.response())
    })
}

fn sessions(rig: &Rig) -> [Vec<(bool, usize)>; 2] {
    [HostKind::HerdrCore, HostKind::Rex].map(|kind| {
        let world = rig.core(kind).world();
        let sessions = world.sessions.iter();
        sessions.map(|it| (it.live, it.typed.len())).collect()
    })
}

fn policy_host(channel: u64, provider: &ProviderKind) -> Option<HostKind> {
    match parent_policy_for(channel, provider.as_str()) {
        PolicyHost::Hosted { endpoint, .. } => Some(endpoint.host),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_terminal_preserves_its_screen_and_restores_other_channels() {
    for (provider, channel) in PROVIDERS.into_iter().zip(12_551_601..) {
        let host = HostKind::HerdrCore;
        let rig = Rig::start(host, provider.clone(), channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()));
        let other = channel + 10;
        for id in [channel, other] {
            change_surface(&rig.pool, id, |s| s.mode = Some(Mode::Stream))
                .await
                .unwrap();
        }
        rig.core(host).reachable(false);
        assert!(!matches!(
            super::super::registry::execution_ended(&rig.record()).await,
            Ok(Some(_))
        ));
        restore_choices(&rig.pool).await.unwrap();
        assert_eq!(mode(&provider, other), Ok(Mode::Stream));
        assert_eq!(mode(&provider, channel), Ok(Mode::Tui));
        rig.core(host).reachable(true);
        let next = PROVIDERS.into_iter().find(|p| *p != provider).unwrap();
        let at = (Some(&rig.pool), &next, channel);
        let refused = Switch::admit_mode(at, (Mode::Tui, false), None, unopened()).await;
        assert_eq!(
            refused.err().as_deref(),
            Some("앞 AI 의 터미널에서 일이 아직 돌고 있어요. 끝난 뒤 다시 켜 주세요.")
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red_terminal_switch_indeterminate_recovery_and_minimal_failure() {
    for (provider, channel) in PROVIDERS.into_iter().zip(7_583_301..) {
        let rig = Rig::start(HostKind::HerdrCore, provider.clone(), channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()));
        let conversation = rig.conversation();

        let switch = moved(&rig, "rex").await;
        rig.core(HostKind::Rex).world().crash = true;
        assert!(rig.greeting().is_err(), "{provider:?}");
        assert_eq!(rig.record().state, HostedState::Pending, "{provider:?}");
        assert_eq!(switching(channel), Some(HostKind::Rex), "{provider:?}");
        assert!(
            terminals(&rig.pool).await.unwrap().is_empty(),
            "{provider:?}"
        );
        let waits = "rex 세션이 아직 열리지 않았어요. 다음 글이 전환을 이어 가요.";
        assert_eq!(told(switch).as_deref(), Some(waits), "{provider:?}");

        rig.core(HostKind::Rex).world().down = false;
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        assert_eq!(rig.conversation(), conversation, "{provider:?}");
        assert_eq!(
            sessions(&rig),
            [vec![(false, 1)], vec![(false, 0), (true, 1)]]
        );
        assert_eq!(
            policy_host(channel, &rig.provider),
            Some(HostKind::Rex),
            "{provider:?}"
        );
        let saved = || async { terminals(&rig.pool).await.unwrap().remove(&channel) };
        assert_eq!(saved().await.as_deref(), Some("rex"), "{provider:?}");

        let switch = moved(&rig, "hc").await;
        rig.core(HostKind::HerdrCore).reachable(false);
        assert!(rig.greeting().is_err(), "{provider:?}");
        assert_eq!(saved().await.as_deref(), Some("rex"), "{provider:?}");
        let failed = "⚠ hc 세션을 열지 못했어요. 다음 글은 rex에서 이어 가요.";
        assert_eq!(told(switch).as_deref(), Some(failed), "{provider:?}");
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        assert_eq!(rig.conversation(), conversation, "{provider:?}");

        rig.core(HostKind::HerdrCore).reachable(true);
        let switch = moved(&rig, "hc").await;
        assert_eq!(rig.greeting(), Ok(()), "{provider:?}");
        assert_eq!(rig.conversation(), conversation, "{provider:?}");
        let done = "터미널 엔진을 hc로 바꿨어요.";
        assert_eq!(told(switch).as_deref(), Some(done), "{provider:?}");
        assert_eq!(saved().await.as_deref(), Some("herdr_core"), "{provider:?}");
        let rex = vec![(false, 0), (false, 1), (false, 1)];
        assert_eq!(sessions(&rig), [vec![(false, 1), (true, 1)], rex]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engine_move_keeps_saved_and_default_official_conversations() {
    let cases = [Some(Mode::Stream), None].map(|saved| PROVIDERS.map(|p| (p, saved)));
    for ((provider, saved), channel) in cases.into_iter().flatten().zip(8_834_301..) {
        let rig = Rig::start(HostKind::HerdrCore, provider.clone(), channel).await;
        rig.answers();
        let id = "019e660d-4859-7522-9cee-8ba7c4e7c745";
        let resume = rig.talks_officially(id).await;
        if saved.is_none() {
            crate::services::provider_hosting::install_provider_hosting_config(
                &crate::config::Config::default(),
            );
            change_surface(&rig.pool, channel, |it| it.mode = None)
                .await
                .unwrap();
        }
        restore_mode(&rig.pool, channel).await.unwrap();
        assert_eq!(mode(&provider, channel), Ok(Mode::Stream));
        let at = (Some(&rig.pool), &provider, channel);
        let switch = Switch::admit(at, "rex", Some(id.into()), false).await;
        let switch = switch.unwrap_or_else(|why| panic!("{why}"));
        switch.begin(Some(resume)).await.unwrap().settle(true).await;
        assert_eq!(
            mode(&provider, channel),
            Ok(Mode::Stream),
            "{provider:?} {saved:?}"
        );
        end_switch(channel, false);
        restore_choices(&rig.pool).await.unwrap();
        assert_eq!(mode(&provider, channel), Ok(Mode::Stream));
        assert_eq!(saved_mode(channel), saved);
        assert_eq!(switch_mode(channel), None);
        assert_eq!(switch_resume(channel).unwrap().native_session, id);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_moved_conversation_goes_on_whichever_input_opens_the_new_session() {
    for (provider, channel) in PROVIDERS.into_iter().zip(7_583_361..) {
        let rig = Rig::start(HostKind::HerdrCore, provider.clone(), channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()));
        let conversation = rig.conversation();
        crate::services::provider_hosting::install_provider_hosting_config(
            &crate::config::Config::default(),
        );
        moved(&rig, "rex").await;
        assert_eq!(mode(&provider, channel), Ok(Mode::Tui));
        end_switch(channel, false);
        restore_choices(&rig.pool).await.unwrap();
        assert_eq!(mode(&provider, channel), Ok(Mode::Tui));
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        assert_eq!(rig.conversation(), conversation, "{provider:?}");
        assert_eq!(
            policy_host(channel, &rig.provider),
            Some(HostKind::Rex),
            "{provider:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clear_after_the_move_opens_a_new_conversation_on_the_new_core() {
    let mut channel = 7_583_401;
    for provider in PROVIDERS {
        for [old, new] in [
            [HostKind::HerdrCore, HostKind::Rex],
            [HostKind::Rex, HostKind::HerdrCore],
        ] {
            for early in [true, false] {
                channel += 1;
                let case = format!("{provider:?} {old:?} -> {new:?} early={early}");
                let rig = Rig::start(old, provider.clone(), channel).await;
                rig.answers();
                assert_eq!(rig.turn(), Ok(()), "{case}");
                let conversation = rig.conversation();
                let moving = moving(&rig, new.label()).await;
                let clear = async {
                    let _order = order(channel).await;
                    forget_conversation(&rig.pool, channel).await.unwrap();
                };
                let end = async {
                    rig.end(old);
                    moving.settle(true).await;
                };
                if early {
                    tokio::join!(biased; clear, end);
                } else {
                    end.await;
                    clear.await;
                }
                let cleared =
                    clear_after_retirement_pg(&rig.pool, rig.row().session_id(), &rig.record())
                        .await;
                assert_eq!(cleared, Ok(true), "{case}");
                assert_eq!(rig.turn(), Ok(()), "{case}");
                assert_ne!(rig.conversation(), conversation, "{case}");
                let saved = terminals(&rig.pool).await.unwrap();
                assert_eq!(saved[&channel], new.as_str(), "{case}");
                assert_eq!(rig.core(new).world().sessions[0].typed.len(), 1, "{case}");
            }
        }
    }
}

#[tokio::test]
async fn terminal_switch_refuses_foreign_owner_before_missing_local_socket() {
    let channel = 7_583_310;
    for (local, expected) in [
        ("command-local", "이 채널은 command-owner에서 실행해요"),
        ("command-owner", "이 노드에 rex 소켓이 설정되어 있지 않아요"),
    ] {
        let _hosts = crate::config::session_hosts::force_for_test(
            Some(local),
            &[(channel, "command-owner")],
        );
        let reason = Switch::admit((None, &ProviderKind::Codex, channel), "rex", None, false)
            .await
            .err()
            .unwrap();
        assert_eq!(reason, expected);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_that_cannot_work_is_refused_before_anything_changes() {
    let channel = 7_583_311;
    let rig = Rig::start(HostKind::Rex, ProviderKind::Codex, channel).await;
    rig.answers();
    assert_eq!(rig.turn(), Ok(()));
    let (codex, agy) = (&ProviderKind::Codex, &ProviderKind::Antigravity);
    let admit = async |pool, provider, channel, engine, kept: &str| {
        let conversation = Some(kept.to_owned());
        let admitted = Switch::admit((pool, provider, channel), engine, conversation, false);
        admitted.await.err()
    };
    let (pool, kept) = (Some(&rig.pool), rig.conversation());
    let own = kept.as_str();
    for (pool, provider, at, engine, kept, why) in [
        (pool, agy, channel, "hc", own, "터미널 엔진을 쓰지 않아요"),
        (
            pool,
            codex,
            channel,
            "tmux",
            own,
            "tmux 소켓이 설정되어 있지 않아요",
        ),
        (
            pool,
            codex,
            channel + 1,
            "hc",
            own,
            "이 채널에는 세션 호스트가 없어요",
        ),
        (pool, codex, channel, "rex", own, "이미 rex에서 실행해요"),
        (None, codex, channel, "hc", own, "저장소를 열 수 없어요"),
        (
            pool,
            codex,
            channel,
            "hc",
            "other",
            "저장된 것과 다른 대화를 열고 있어요",
        ),
    ] {
        let refused = admit(pool, provider, at, engine, kept).await;
        let refused = refused.unwrap_or_default();
        assert!(refused.contains(why), "{engine} {kept}: {refused:?}");
    }
    rig.core(HostKind::HerdrCore).reachable(false);
    let refused = admit(pool, codex, channel, "hc", own).await;
    let refused = refused.unwrap_or_default();
    assert!(refused.contains("hc이(가) 응답하지 않아요"), "{refused:?}");
    rig.core(HostKind::HerdrCore).reachable(true);
    assert_eq!(admit(pool, codex, channel, "hc", own).await, None);
    assert_eq!(sessions(&rig), [vec![], vec![(true, 1)]]);
    assert_eq!((switching(channel), rig.turn()), (None, Ok(())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_whose_old_session_was_kept_changes_and_tells_nothing() {
    let rig = Rig::start(HostKind::Rex, ProviderKind::Claude, 7_583_321).await;
    rig.answers();
    assert_eq!(rig.turn(), Ok(()));
    let at = (Some(&rig.pool), &rig.provider, rig.channel);
    let switch = Switch::admit(at, "hc", None, false).await;
    let switch = switch.unwrap_or_else(|why| panic!("{why}"));
    assert_eq!(told(switch.outcome), None);
    assert_eq!(rig.turn(), Ok(()));
    assert_eq!(sessions(&rig), [vec![], vec![(true, 2)]]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_restores_the_saved_choice() {
    let channel = 7_583_331;
    let rig = Rig::start(HostKind::HerdrCore, ProviderKind::Claude, channel).await;
    rig.answers();
    assert_eq!(rig.turn(), Ok(()));
    moved(&rig, "rex").await;
    assert_eq!(rig.turn(), Ok(()));
    let forget = || install_choices(HashMap::new());

    let unknown = end_terminal_move(&rig.pool, channel + 1, Some("tmux")).await;
    unknown.unwrap();
    forget();
    restore_choices(&rig.pool).await.unwrap();
    assert_eq!(
        (switching(channel), policy_host(channel, &rig.provider)),
        (None, Some(HostKind::Rex))
    );
    assert_eq!(
        policy_host(channel + 1, &rig.provider),
        None,
        "an unknown host chooses nothing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_before_the_old_session_ended_forgets_the_move() {
    let channel = 7_583_335;
    let rig = Rig::start(HostKind::HerdrCore, ProviderKind::Claude, channel).await;
    rig.answers();
    assert_eq!(rig.turn(), Ok(()));
    let at = (Some(&rig.pool), &rig.provider, channel);
    let switch = Switch::admit(at, "rex", None, false).await.ok().unwrap();
    drop(switch.begin(None).await.ok().unwrap());
    restore_choices(&rig.pool).await.unwrap();
    assert_eq!(switching(channel), None);
    assert_eq!(rig.turn(), Ok(()));
    assert_eq!(sessions(&rig), [vec![(true, 2)], vec![]]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_while_the_new_core_creates_goes_on_there_and_leaves_one_session() {
    for (provider, channel) in PROVIDERS.into_iter().zip(7_583_351..) {
        let rig = Rig::start(HostKind::HerdrCore, provider.clone(), channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()));
        let conversation = rig.conversation();
        moved(&rig, "rex").await;
        rig.core(HostKind::Rex).world().crash = true;
        assert!(rig.greeting().is_err(), "{provider:?}");
        rig.core(HostKind::Rex).world().down = false;
        end_switch(channel, false);
        assert!(rig.turn().is_err(), "{provider:?}");

        restore_choices(&rig.pool).await.unwrap();
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        assert_eq!(rig.conversation(), conversation, "{provider:?}");
        assert_eq!(
            sessions(&rig),
            [vec![(false, 1)], vec![(false, 0), (true, 1)]]
        );
        let saved = terminals(&rig.pool).await.unwrap();
        assert_eq!(saved, HashMap::from([(channel, "rex".to_owned())]));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_thread_stays_on_its_core_when_its_parent_moves_and_follows_once_it_ended() {
    use super::super::surface_policy::relayed;
    use super::super::thread_host::{parent_policy, saved_mode_for_test};

    let (parent, thread) = (7_583_340, 7_583_341);
    let rig = Rig::open(
        HostKind::HerdrCore,
        ProviderKind::Claude,
        thread,
        Some(parent),
    )
    .await;
    saved_mode_for_test(parent, Some(Mode::Tui));
    for provider in PROVIDERS {
        note_provider_live(
            thread,
            provider.as_str(),
            Some((HostKind::Rex, Mode::Stream)),
        );
        assert!(relayed(thread), "{provider:?}");
        assert!(
            matches!(parent_policy(thread), PolicyHost::Hosted { endpoint, .. } if endpoint.host == HostKind::Rex)
        );
        note_provider_live(thread, provider.as_str(), None);
        assert!(!relayed(thread));
    }
    saved_mode_for_test(parent, None);
    rig.answers();
    assert_eq!(rig.turn(), Ok(()));
    let at = (Some(&rig.pool), &rig.provider, parent);
    let switch = Switch::admit(at, "rex", None, false).await;
    let begun = switch
        .unwrap_or_else(|why| panic!("{why}"))
        .begin(None)
        .await;
    begun.ok().unwrap().settle(true).await;
    end_switch(parent, true);
    assert_eq!(policy_host(parent, &rig.provider), Some(HostKind::Rex));
    assert_eq!(rig.turn(), Ok(()));
    assert_eq!(sessions(&rig), [vec![(true, 2)], vec![]]);
    rig.end(HostKind::HerdrCore);
    assert_eq!(rig.turn(), Ok(()));
    assert_eq!(sessions(&rig), [vec![(false, 2)], vec![(true, 1)]]);
    install_choices(HashMap::new());
}

#[test]
fn switching_ai_and_ending_the_relay_preserve_the_original_screen() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::org_catalog::{AuthCatalogSnapshot, OrgSchema};
    use crate::services::org_schema::configured_launch_profile_for_test;
    use crate::services::session_host::thread_host::saved_mode_for_test;
    use crate::services::tui_o::cutover::test_override::force_channels;
    use ProviderKind::{Claude, Codex};

    for (channel, kind, owner, other) in [
        (12_551_171, CodexTui, Claude, Codex),
        (12_551_172, ClaudeTui, Codex, Claude),
    ] {
        let _channels = force_channels(&[(channel, kind)]);
        let org: OrgSchema = serde_json::from_value(serde_json::json!({
            "version": 1,
            "agents": {"one": {"display_name": "One", "provider": owner.as_str(), "auth_profile": "original"}},
            "channels": {"by_id": {channel.to_string(): {"agent": "one", "auth_profile": "pinned"}}},
            "provider_auth_profiles": {
                "pinned": {"provider": owner.as_str()},
                "original": {"provider": owner.as_str()},
                "alternate": {"provider": other.as_str()}
            },
            "provider_auth_primary_profiles": {other.as_str(): "alternate"}
        })).unwrap();
        let mut catalog = AuthCatalogSnapshot::from(org);
        let account = |catalog: &AuthCatalogSnapshot, ai: &ProviderKind, id| {
            configured_launch_profile_for_test(Some(catalog), ai, id, Some("one")).unwrap()
        };
        assert_eq!(account(&catalog, &owner, Some(channel)), "pinned");
        saved_mode_for_test(channel, Some(Mode::Stream));
        note_provider_live(
            channel,
            owner.as_str(),
            Some((HostKind::HerdrCore, Mode::Tui)),
        );
        note_provider_live(channel, other.as_str(), Some((HostKind::Rex, Mode::Stream)));
        assert_eq!(account(&catalog, &other, Some(channel)), "alternate");
        assert_eq!(account(&catalog, &other, None), "alternate");
        catalog.primary_profiles.clear();
        assert_eq!(account(&catalog, &other, Some(channel)), "default");
        assert_eq!(mode(&other, channel), Ok(Mode::Stream));
        assert_eq!(mode(&owner, channel), Ok(Mode::Tui));
        assert_eq!(
            super::super::surface_policy::writer_kind(channel),
            super::super::surface_policy::provider_kind(owner.as_str())
        );
        note_provider_live(channel, other.as_str(), None);
        assert_eq!(account(&catalog, &owner, Some(channel)), "pinned");
        assert_eq!(account(&catalog, &owner, None), "original");
        assert_eq!(mode(&owner, channel), Ok(Mode::Tui));
        note_provider_live(channel, owner.as_str(), None);
        assert_eq!(mode(&owner, channel), Ok(Mode::Stream));
        super::super::thread_host::begin_for(
            channel,
            HostKind::Rex,
            None,
            Some(Mode::Tui),
            other.as_str().into(),
        );
        assert_eq!(mode(&other, channel), Ok(Mode::Tui));
        assert_eq!(mode(&owner, channel), Ok(Mode::Stream));
        end_switch(channel, false);
        saved_mode_for_test(channel, None);
    }
}

#[test]
fn a_live_agy_thread_keeps_its_screen_until_it_ends_when_its_parent_turns_it_off() {
    let (parent, thread) = (11_415_811, 11_415_812);
    let _child = force_relation_for_test(thread, Relation::Child { parent });
    let host = HostKind::HerdrCore;
    let now = || current_mode(&ProviderKind::Antigravity, thread, false);
    let choose = |mode| {
        begin_move(parent, host, None, Some(mode));
        end_switch(parent, true);
    };
    choose(Mode::Tui);
    note_live(thread, Some((host, Mode::Tui)));
    choose(Mode::Stream);
    assert_eq!(now(), Ok(Mode::Tui));
    note_live(thread, None);
    assert_eq!(now(), Ok(Mode::Stream));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_moved_thread_goes_on_with_its_own_conversation() {
    for (provider, channel) in PROVIDERS.into_iter().zip(7_583_371..) {
        let parent = Some(7_583_370);
        let rig = Rig::open(HostKind::HerdrCore, provider.clone(), channel, parent).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        let conversation = rig.conversation();
        for (engine, host) in [("rex", HostKind::Rex), ("hc", HostKind::HerdrCore)] {
            moved(&rig, engine).await;
            assert_eq!(rig.greeting(), Ok(()), "{provider:?} to {engine}");
            assert_eq!(rig.conversation(), conversation, "{provider:?} to {engine}");
            let now = (switching(channel), policy_host(channel, &rig.provider));
            assert_eq!(now, (None, Some(host)), "{provider:?} to {engine}");
            assert_eq!(rig.turn(), Ok(()), "{provider:?} to {engine}");
        }
        let expected = [vec![(false, 1), (true, 2)], vec![(false, 2)]];
        assert_eq!(sessions(&rig), expected, "{provider:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_between_the_bind_and_the_save_finishes_the_move() {
    type Rows = Vec<(String, String)>;
    let cases = [None, Some(7_583_380)].map(|parent| PROVIDERS.map(|provider| (parent, provider)));
    for ((parent, provider), channel) in cases.into_iter().flatten().zip(7_583_381..) {
        let case = format!("{provider:?} under {parent:?}");
        let rig = Rig::open(HostKind::HerdrCore, provider, channel, parent).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{case}");
        let conversation = rig.conversation();
        moved(&rig, "rex").await;
        let read = "SELECT key, value FROM kv_meta WHERE starts_with(key, 'channel_pref:')";
        let before: Rows = sqlx::query_as(read).fetch_all(&rig.pool).await.unwrap();
        assert_eq!(rig.turn(), Ok(()), "{case}");

        let unsaved = sqlx::query("DELETE FROM kv_meta WHERE starts_with(key, 'channel_pref:')");
        unsaved.execute(&rig.pool).await.unwrap();
        for (key, value) in before {
            let row = sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2)");
            let row = row.bind(key).bind(value).execute(&rig.pool).await;
            row.unwrap();
        }
        install_choices(HashMap::new());
        note_live(channel, None);
        restore_choices(&rig.pool).await.unwrap();
        assert_eq!(switching(channel), Some(HostKind::Rex), "{case}");
        assert_eq!(rig.turn(), Ok(()), "{case}");
        assert_eq!(switching(channel), None, "{case}");
        let saved = terminals(&rig.pool).await.unwrap();
        assert_eq!(
            saved,
            HashMap::from([(channel, "rex".to_owned())]),
            "{case}"
        );
        assert_eq!(rig.conversation(), conversation, "{case}");
        assert_eq!(
            sessions(&rig),
            [vec![(false, 1)], vec![(true, 2)]],
            "{case}"
        );
        restore_choices(&rig.pool).await.unwrap();
        assert_eq!(switching(channel), None, "{case}: a finished move");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asking_whether_a_core_answers_opens_and_ends_nothing_there() {
    let channel = 7_583_391;
    let rig = Rig::start(HostKind::HerdrCore, ProviderKind::Claude, channel).await;
    rig.answers();
    assert_eq!(rig.turn(), Ok(()));
    let rex = rig.core(HostKind::Rex);
    rex.world().on_create = None;
    let foreign = rex.host().create(&CreateSpec {
        host_name: &build_hosted_session_name(channel),
        cwd: std::path::Path::new("/"),
        argv: &["/bin/program".to_owned()],
        env: &[],
        idempotency_key: "foreign",
        labels: &[],
    });
    foreign.unwrap();
    rex.world().calls.clear();
    let at = (Some(&rig.pool), &rig.provider, channel);
    let admitted = Switch::admit(at, "rex", Some(rig.conversation()), false).await;
    assert_eq!(admitted.err(), None);
    let world = rex.world();
    let changed = |call: &String| matches!(call.as_str(), "session.create" | "session.destroy");
    assert!(!world.calls.iter().any(changed), "{:?}", world.calls);
    assert_eq!(world.sessions.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_opened_a_conversation_named_like_the_kept_one_is_not_moved() {
    let rig = Rig::start(HostKind::Rex, ProviderKind::Codex, 7_583_395).await;
    rig.answers();
    assert_eq!(rig.turn(), Ok(()));
    let own = rig.conversation();
    rig.core(HostKind::Rex).world().sessions[0].conversation = format!("{own}-other");
    let at = (Some(&rig.pool), &rig.provider, rig.channel);
    let refused = Switch::admit(at, "hc", Some(own), false).await.err();
    let refused = refused.unwrap_or_default();
    assert!(refused.contains("다른 대화를 열고 있어요"), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_whose_resume_command_rex_only_detected_moves_with_its_saved_conversation() {
    let fresh = [["claude", "--session-id"], ["codex", "--no-daemon"]];
    for ((provider, argv), channel) in PROVIDERS.into_iter().zip(fresh).zip(7_583_397..) {
        let rig = Rig::start(HostKind::Rex, provider.clone(), channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        let conversation = rig.conversation();
        {
            let session = &mut rig.core(HostKind::Rex).world().sessions[0];
            (session.resumes, session.resume_source) = (argv, Some("detected"));
        }
        moved(&rig, "hc").await;
        assert_eq!(rig.greeting(), Ok(()), "{provider:?}");
        assert_eq!(rig.conversation(), conversation, "{provider:?}");
        assert_eq!(
            policy_host(channel, &rig.provider),
            Some(HostKind::HerdrCore)
        );
    }
}

fn unopened() -> Opener {
    Box::new(|| Box::pin(async { Err("the server stopped".into()) }))
}

async fn changing(rig: &Rig, mode: Mode, resume: Option<EffortResume>, open: Opener) -> Moving {
    let at = (Some(&rig.pool), &rig.provider, rig.channel);
    let switch = Switch::admit_mode(at, (mode, false), Some(rig.conversation()), open).await;
    let switch = switch.unwrap_or_else(|why| panic!("{why}"));
    let moved = || moved_conversation(&rig.record(), "restart-operation".into()).unwrap();
    switch.begin(resume.or_else(moved)).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_host_mode_switch_carries_the_conversation() {
    for (provider, channel) in PROVIDERS.into_iter().zip(7_583_421..) {
        let rig = Rig::start(HostKind::Rex, provider.clone(), channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        let conversation = rig.conversation();
        let (heard, opened) = tokio::sync::oneshot::channel();
        let (pool, kind) = (rig.pool.clone(), provider.clone());
        let open: Opener = Box::new(move || {
            Box::pin(async move {
                let _ = heard.send((mode(&kind, channel), switch_resume(channel)));
                settle_move(&pool, channel, Some("rex")).await?;
                if kind == ProviderKind::Codex {
                    tokio::time::pause();
                    std::future::pending::<()>().await;
                }
                Ok(false)
            })
        });
        let moving = changing(&rig, Mode::Stream, None, open).await;
        let outcome = moving.0.outcome.clone();
        rig.end(HostKind::Rex);
        block_in_place(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(moving.settle(true));
        });
        let (opened_in, resume) = opened.await.unwrap();
        assert_eq!(opened_in, Ok(Mode::Stream), "{provider:?}");
        let carried = resume.as_ref().map(|resume| &resume.native_session);
        assert_eq!(carried, Some(&conversation), "{provider:?}");
        let done = "공식 통신 방식으로 바꿨어요.";
        let reply = outcome.response().await.unwrap();
        if provider == ProviderKind::Codex {
            assert_eq!(
                reply,
                format!("{done} 이전 대화가 이어졌는지는 확인하지 못했어요.")
            );
        } else {
            assert_eq!(reply, done);
        }
        restore_mode(&rig.pool, channel).await.unwrap();
        assert_eq!(mode(&provider, channel), Ok(Mode::Stream), "{provider:?}");

        let moving = changing(&rig, Mode::Tui, resume, unopened()).await;
        let pending = moving.0.outcome.clone();
        moving.settle(true).await;
        assert_eq!(switch_mode(channel), Some(Mode::Tui));
        assert!(
            pending
                .response()
                .await
                .unwrap()
                .contains("다음 글이 전환을 이어 가요")
        );
        let at = (Some(&rig.pool), &provider, channel);
        assert!(
            Switch::admit_mode(at, (Mode::Tui, false), None, unopened())
                .await
                .is_err()
        );
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        assert_eq!(rig.conversation(), conversation, "{provider:?}");
        let now = (
            switch_mode(channel),
            mode(&provider, channel),
            policy_host(channel, &rig.provider),
        );
        assert_eq!(now, (None, Ok(Mode::Tui), Some(HostKind::Rex)));
        assert_eq!(sessions(&rig), [vec![], vec![(false, 1), (true, 1)]]);

        let pool = rig.pool.clone();
        let lost: Opener = Box::new(move || {
            Box::pin(async move {
                settle_move(&pool, channel, Some("rex")).await?;
                Ok(true)
            })
        });
        let moving = changing(&rig, Mode::Stream, None, lost).await;
        let outcome = moving.0.outcome.clone();
        rig.end(HostKind::Rex);
        moving.settle(true).await;
        let response = outcome.response().await.unwrap();
        assert_eq!(
            response,
            format!("{done} 이전 대화를 이어 갈 수 없어 새 대화로 시작해요.")
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mode_switch_restarts_at_each_durable_boundary() {
    let restart = async |rig: &Rig| {
        end_switch(rig.channel, false);
        note_live(rig.channel, None);
        restore_choices(&rig.pool).await.unwrap();
        (
            switch_mode(rig.channel),
            mode(&rig.provider, rig.channel).unwrap(),
        )
    };
    for (provider, channel) in PROVIDERS.into_iter().zip(7_583_431..) {
        let rig = Rig::start(HostKind::HerdrCore, provider.clone(), channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        let conversation = rig.conversation();

        crate::services::provider_hosting::install_provider_hosting_config(
            &crate::config::Config::default(),
        );
        let thread = channel + 13_069_000;
        let _child = force_relation_for_test(thread, Relation::Child { parent: channel });
        assert_eq!(mode(&provider, thread), Ok(Mode::Stream));
        assert_eq!(mode(&provider, channel), Ok(Mode::Tui));
        drop(changing(&rig, Mode::Stream, None, unopened()).await);
        assert_eq!(restart(&rig).await, (None, Mode::Tui), "{provider:?}");
        let waiting = interrupted(&rig.pool, &provider).await.unwrap();
        let (at, wanted, asked) = &waiting[0];
        assert_eq!((waiting.len(), *at, *wanted), (1, channel, Mode::Stream));
        assert!(!asked.new);
        let chosen = choose_next(&rig.pool, channel, 2, (Mode::Tui, true));
        chosen.await.unwrap();
        let late = choose_next(&rig.pool, channel, 1, (Mode::Stream, false));
        late.await.unwrap();
        end_asked_move(&rig.pool, channel, asked).await.unwrap();
        let waiting = interrupted(&rig.pool, &provider).await.unwrap();
        let (_, wanted, asked) = &waiting[0];
        assert_eq!((*wanted, asked.new), (Mode::Tui, true), "{provider:?}");
        let back = choose_next(&rig.pool, channel, 3, (Mode::Tui, true));
        back.await.unwrap();
        end_asked_move(&rig.pool, channel, asked).await.unwrap();
        assert_eq!(terminal_moves(&rig.pool).await.unwrap().len(), 1);
        assert_eq!(restart(&rig).await, (None, Mode::Tui), "{provider:?}");
        assert_eq!(saved_mode(channel), Some(Mode::Tui), "{provider:?}");
        assert!(terminal_moves(&rig.pool).await.unwrap().is_empty());
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        assert_eq!(sessions(&rig), [vec![(true, 2)], vec![]], "{provider:?}");

        let moving = changing(&rig, Mode::Stream, None, unopened()).await;
        rig.end(HostKind::HerdrCore);
        drop(moving);
        let resumed = (Some(Mode::Stream), Mode::Stream);
        assert_eq!(restart(&rig).await, resumed, "{provider:?}");
        let resume = switch_resume(channel);
        let carried = resume.as_ref().map(|resume| &resume.native_session);
        assert_eq!(carried, Some(&conversation), "{provider:?}");
        let at = (Some(&rig.pool), &provider, channel);
        let again = Switch::admit_mode(
            at,
            (Mode::Tui, false),
            Some(conversation.clone()),
            unopened(),
        );
        assert_eq!(
            again.await.err().as_deref(),
            Some("세션 전환 중이에요. 전환이 끝난 뒤 다시 시도해 주세요."),
            "{provider:?}"
        );
        assert_eq!(switch_mode(channel), Some(Mode::Stream), "{provider:?}");

        let arrived = settle_move(&rig.pool, channel, Some("herdr_core")).await;
        arrived.unwrap();
        assert_eq!(restart(&rig).await, (None, Mode::Stream), "{provider:?}");

        changing(&rig, Mode::Tui, resume, unopened())
            .await
            .settle(true)
            .await;
        let resumed = (Some(Mode::Tui), Mode::Tui);
        assert_eq!(restart(&rig).await, resumed, "{provider:?}");
        rig.core(HostKind::HerdrCore).world().crash = true;
        assert!(rig.turn().is_err(), "{provider:?}");
        rig.core(HostKind::HerdrCore).world().down = false;
        assert_eq!(restart(&rig).await, resumed, "{provider:?}");
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        assert_eq!(rig.conversation(), conversation, "{provider:?}");
        assert_eq!(restart(&rig).await, (None, Mode::Tui), "{provider:?}");
        assert_eq!(saved_mode(channel), Some(Mode::Tui), "{provider:?}");
        assert_eq!(mode(&provider, thread), Ok(Mode::Tui));
        let opened = [vec![(false, 2), (false, 0), (true, 1)], vec![]];
        assert_eq!(sessions(&rig), opened, "{provider:?}");

        drop(self::moving(&rig, "rex").await);
        let refused = choose_next(&rig.pool, channel, 4, (Mode::Stream, false));
        refused.await.unwrap();
        let (_, moved) = terminal_moves(&rig.pool).await.unwrap().remove(0);
        assert_eq!(moved.unwrap().mode, None, "{provider:?}");
        end_terminal_move(&rig.pool, channel, None).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_restored_past_its_wait_is_told_once() {
    let restart = async |rig: &Rig, age_seconds: Option<i64>| {
        let id = rig.channel.to_string();
        let saved = Setting("channel_pref:terminal_move", &id);
        let row = saved.read(&rig.pool).await.unwrap().unwrap();
        let mut row: serde_json::Value = serde_json::from_str(&row).unwrap();
        if let Some(seconds) = age_seconds {
            row["asked"]["at"] = json!(Utc::now() - chrono::Duration::seconds(seconds));
            saved.put(&rig.pool, &row.to_string(), false).await.unwrap();
        }
        end_switch(rig.channel, false);
        note_live(rig.channel, None);
        restore_choices(&rig.pool).await.unwrap();
        assert!(switch_mode(rig.channel).is_some());
        row
    };
    let told = async |rig: &Rig| {
        sleep(Duration::from_secs(3)).await;
        let count = "SELECT COUNT(*) FROM message_outbox WHERE target=$1 AND bot=$2 AND content=$3";
        sqlx::query_scalar::<_, i64>(count)
            .bind(format!("channel:{}", rig.channel))
            .bind(rig.provider.as_str())
            .bind("아직 열리지 않았어요. 다음 글이 전환을 이어 가요.")
            .fetch_one(&rig.pool)
            .await
            .unwrap()
    };
    for (provider, channel) in PROVIDERS.into_iter().zip(7_583_451..) {
        let rig = Rig::start(HostKind::HerdrCore, provider.clone(), channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        let moving = changing(&rig, Mode::Stream, None, unopened()).await;
        rig.end(HostKind::HerdrCore);
        drop(moving);
        for age_seconds in [Some(121), None] {
            restart(&rig, age_seconds).await;
            assert_eq!(told(&rig).await, 1, "{provider:?}");
        }
        let resume = switch_resume(channel);
        let arrive = async || settle_move(&rig.pool, channel, Some("herdr_core")).await;
        arrive().await.unwrap();

        let answered = changing(&rig, Mode::Tui, resume.clone(), unopened()).await;
        answered.settle(true).await;
        let row = restart(&rig, None).await;
        assert_eq!(row.get("asked"), Some(&serde_json::Value::Null));
        assert_eq!(told(&rig).await, 1, "already answered {provider:?}");
        arrive().await.unwrap();

        drop(changing(&rig, Mode::Stream, resume, unopened()).await);
        restart(&rig, Some(118)).await;
        arrive().await.unwrap();
        assert_eq!(told(&rig).await, 1, "finished in time {provider:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mode_boot_corruption_is_channel_scoped() {
    for (provider, channel) in PROVIDERS.into_iter().zip([7_583_441, 8_834_281]) {
        let mut rig = Rig::start(HostKind::HerdrCore, provider, channel).await;
        let _writer = rig.ready_writer();
        rig.answers();
        let pool = rig.pool.clone();
        let [ranges, switch, whole] = [1, 2, 3].map(|n| channel + n);
        let stream = async |channel| {
            let saved = change_surface(&pool, channel, |it| it.mode = Some(Mode::Stream));
            saved.await.unwrap();
        };
        for channel in [ranges, switch, whole] {
            stream(channel).await;
        }
        let write = async |key: String, value: &str| {
            let write = "INSERT INTO kv_meta (key, value) VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value";
            let write = sqlx::query(write).bind(key).bind(value);
            write.execute(&pool).await.unwrap();
        };
        let broken = r#"{"mode":"stream","applied":"stream","ranges":[{"from":"x"}]}"#;
        write(format!("channel_pref:tuimode:{ranges}"), broken).await;
        write(format!("channel_pref:terminal_move:{switch}"), "{").await;

        restore_choices(&pool).await.unwrap();
        assert!(restore_mode(&pool, ranges).await.is_err());
        assert!(restore_mode(&pool, switch).await.is_err());
        assert!(mode(&rig.provider, ranges).is_err() && mode(&rig.provider, switch).is_err());
        assert_eq!(mode(&rig.provider, whole), Ok(Mode::Stream));
        assert_eq!(rig.turn(), Ok(()));
        let first = rig.prompt;
        let conversation = rig.conversation();

        let repaired = r#"{"mode":"stream","applied":"stream"}"#;
        write(format!("channel_pref:tuimode:{ranges}"), repaired).await;
        restore_mode(&pool, ranges).await.unwrap();
        assert_eq!(mode(&rig.provider, ranges), Ok(Mode::Stream));
        assert!(mode(&rig.provider, switch).is_err());

        let own = format!("channel_pref:tuimode:{channel}");
        write(own.clone(), broken).await;
        restore_choices(&pool).await.unwrap();
        assert!(restore_mode(&pool, channel).await.is_err());
        use crate::services::turn_host::{HostedRefusal, TurnHost, for_turn};
        let key = rig.session_key();
        let held = for_turn(Some(&pool), &rig.provider, channel, Some(&key)).await;
        assert!(matches!(
            held,
            TurnHost::Refused(HostedRefusal::OWriterNotReady)
        ));
        assert_eq!(rig.conversation(), conversation);
        assert_eq!(mode(&rig.provider, whole), Ok(Mode::Stream));

        write(own, r#"{"mode":"tui","applied":"tui"}"#).await;
        restore_mode(&pool, channel).await.unwrap();
        assert_eq!(mode(&rig.provider, channel), Ok(Mode::Tui));
        let reopened = for_turn(Some(&pool), &rig.provider, channel, Some(&key)).await;
        assert!(matches!(reopened, TurnHost::Hosted(_)), "{reopened:?}");
        for prompt in ["first after repair", "second after repair"] {
            rig.prompt = prompt;
            assert_eq!(rig.turn(), Ok(()), "{:?}: {prompt}", rig.provider);
            assert_eq!(rig.conversation(), conversation);
        }
        let world = rig.core(HostKind::HerdrCore).world();
        let typed: Vec<_> = world
            .sessions
            .iter()
            .flat_map(|session| session.typed.iter().map(|prompt| prompt.trim()))
            .collect();
        assert_eq!(
            typed,
            [first, "first after repair", "second after repair"],
            "{:?}",
            rig.provider
        );
    }
}

#[tokio::test]
async fn new_execution_reads_mode_committed_by_previous_owner() {
    let rig = Rig::start(HostKind::HerdrCore, ProviderKind::Claude, 7_583_459).await;
    let channel = rig.channel;
    assert_eq!(mode(&rig.provider, channel), Ok(Mode::Tui));
    let agy = mode(&ProviderKind::Antigravity, channel);
    assert_eq!(agy, Ok(Mode::Stream));
    let committed = change_surface(&rig.pool, channel, |surface| {
        surface.mode = Some(Mode::Stream);
        surface.applied = Mode::Stream;
    });
    committed.await.unwrap();
    let pool = rig.pool.clone();
    tokio::spawn(async move { restore_mode(&pool, channel).await.unwrap() })
        .await
        .unwrap();
    assert_eq!(mode(&rig.provider, channel), Ok(Mode::Stream));
}

async fn keeps_its_conversation(provider: ProviderKind, first: u64) {
    let id = "019e660d-4859-7522-9cee-8ba7c4e7c745";
    let mut channel = first;
    for parent in [None, Some(first - 1)] {
        for officially in [true, false] {
            channel += 1;
            let case = format!("{provider:?} under {parent:?}, officially={officially}");
            let mut rig = Rig::open(HostKind::Rex, provider.clone(), channel, parent).await;
            let _writer = rig.ready_writer();
            rig.answers();
            let mut conversation = id.to_owned();
            if !officially {
                assert_eq!(rig.turn(), Ok(()), "{case}");
                conversation = rig.conversation();
                crate::services::provider_hosting::install_provider_hosting_config(
                    &crate::config::Config::default(),
                );
                assert_eq!(mode(&provider, channel), Ok(Mode::Tui), "{case}");
                rig.end(HostKind::Rex);
                assert_eq!(mode(&provider, channel), Ok(Mode::Stream), "{case}");
                let ids = rig
                    .row()
                    .provider_session_ids(&rig.pool)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    ids.raw_provider_session_id.as_ref(),
                    Some(&conversation),
                    "{case}"
                );
            }
            let resume = rig.talks_officially(&conversation).await;
            restore_mode(&rig.pool, channel).await.unwrap();
            let at = (Some(&rig.pool), &rig.provider, channel);
            let switch = Switch::admit_mode(
                at,
                (Mode::Tui, false),
                Some(conversation.clone()),
                unopened(),
            );
            let switch = switch.await.unwrap_or_else(|why| panic!("{case}: {why}"));
            switch.begin(Some(resume)).await.unwrap().settle(true).await;

            let prompt = std::mem::take(&mut rig.prompt);
            assert_eq!(rig.turn(), Ok(()), "{case}: opening");
            assert_eq!(mode(&provider, channel), Ok(Mode::Tui), "{case}");
            if provider == ProviderKind::Codex {
                rig.notes_settings(&conversation);
            }
            rig.prompt = prompt;
            for input in 1..=2 {
                assert_eq!(rig.turn(), Ok(()), "{case}: input {input}");
                assert_eq!(rig.conversation(), conversation, "{case}: input {input}");
                assert_eq!(switch_mode(channel), None, "{case}: input {input}");
            }

            let moving = changing(&rig, Mode::Stream, None, unopened()).await;
            rig.end(HostKind::Rex);
            moving.settle(true).await;
            let carried = switch_resume(channel).map(|resume| resume.native_session);
            assert_eq!(carried, Some(conversation), "{case}: back to official");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claude_conversation_goes_on_through_both_modes_wherever_it_began() {
    keeps_its_conversation(ProviderKind::Claude, 8_834_100).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_conversation_goes_on_through_both_modes_wherever_it_began() {
    keeps_its_conversation(ProviderKind::Codex, 8_834_200).await;
}
