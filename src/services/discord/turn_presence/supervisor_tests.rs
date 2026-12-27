use crate::services::discord::turn_presence::activity::Reading;
use crate::services::discord::turn_presence::supervisor::tests::{
    BUSY, Fake, IDLE, UNKNOWN, supervise, tick_settled, typing_counts, wait,
};
use crate::services::discord::turn_presence::supervisor::{
    Action, NOTICE_EVERY, Presence, REGISTERED, Started, Supervisor, TICK, TYPING_EVERY, apply,
    lock, observes, register, registered, status, typed, unknown_snapshots,
};
#[cfg(unix)]
use crate::services::discord::turn_presence::supervisor::{Effects, LiveEffects};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::turn_mode::TestConfirmation;
use poise::serenity_prelude::ChannelId;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::time::Instant;

async fn leave_queue_on_disk(token_hash: &str, channel: u64, message: u64) {
    use crate::services::turn_orchestrator::{QueuePersistenceContext, test_support};
    let earlier = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(channel);
    test_support::admit_v2_fixture(
        &earlier.mailbox(channel),
        channel,
        crate::services::discord::health::test_support::queued_at_generation(message, 1),
        &QueuePersistenceContext::new(&ProviderKind::Claude, token_hash, None),
    )
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn busy_types_at_once_then_at_refresh_interval_and_idle_stops_it() {
    let interval = TYPING_EVERY.as_secs();
    for (channel, has_token, refreshes, after_idle) in [
        (6_200_001, false, 4, 40),
        (6_200_003, true, 2, interval * 5),
    ] {
        let _confirmed = TestConfirmation::new(channel);
        let fake = Fake::new(&[channel], BUSY);
        fake.token.store(has_token, Ordering::SeqCst);
        let run = supervise(&fake);
        wait(interval * refreshes + 1).await;
        let expected = (0..=refreshes).map(|n| interval * n).collect::<Vec<_>>();
        assert_eq!(fake.typed_secs(channel), expected);
        fake.set(channel, IDLE);
        wait(TICK.as_secs()).await;
        assert_eq!(status(channel).unwrap()["activity"], "idle");
        wait(after_idle).await;
        run.abort();
        assert_eq!(fake.typed_secs(channel), expected);
        assert_eq!(typing_counts(channel), (refreshes + 1, 0));
        assert_eq!(fake.token.load(Ordering::SeqCst), has_token);
    }
}

#[tokio::test(start_paused = true)]
async fn a_send_overtaken_by_idle_counts_nothing_and_schedules_nothing() {
    let channel = 6_200_002;
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], BUSY);
    lock(&fake.typing_delay).insert(channel, Duration::from_secs(5));
    let run = supervise(&fake);
    wait(1).await;
    fake.set(channel, IDLE);
    wait(60).await;
    run.abort();
    assert_eq!(fake.typed_secs(channel), [0]);
    assert_eq!(typing_counts(channel), (0, 0));

    let (mut presence, now) = (Presence::default(), Instant::now());
    let read = |observed| Reading::unwatched_for_tests(observed, Some("pane"), Some("/t.jsonl"));
    let mut first = None;
    for observed in [BUSY, IDLE, BUSY] {
        let actions = apply(
            &mut presence,
            channel,
            now,
            &read(observed),
            (false, None, false),
            None,
        );
        first = first.or(actions.into_iter().find_map(|action| match action {
            Action::Typing(generation) => Some(generation),
            _ => None,
        }));
    }
    typed(&mut presence, channel, first.unwrap(), now, Ok(()));
    assert_eq!(presence.next_typing_at, None);
    let typing = &presence.json()["typing"];
    assert_eq!(
        (&typing["sent_ok_total"], &typing["late_ok_total"]),
        (&0.into(), &1.into())
    );
}

#[tokio::test(start_paused = true)]
async fn unknown_for_a_minute_notices_once_per_cause_spell() {
    let channel = 6_200_004;
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], UNKNOWN);
    *lock(&fake.head) = Some(7);
    let run = supervise(&fake);
    wait(59).await;
    assert_eq!(fake.notices(), []);
    wait(2).await;
    fake.set(channel, IDLE);
    wait(10).await;
    fake.set(channel, UNKNOWN);
    wait(20 * 60).await;
    assert_eq!(fake.notice_secs(), [60, 132]);
    wait(10 * 60).await;
    run.abort();
    assert_eq!(fake.notice_secs(), [60, 132]);
    assert!(fake.notices()[0].1.contains(r"(사유: facts\_halted)"));
    assert!(status(channel).unwrap()["unknown_notice"]["posted_at"].is_string());
}

#[tokio::test(start_paused = true)]
async fn unknown_without_input_notices_only_when_a_waiting_head_is_affected() {
    let channel = 6_200_031;
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], UNKNOWN);
    let mut supervisor = Supervisor::new(fake.clone());
    let presence = supervisor.presence(channel);
    tick_settled(&supervisor, channel).await;
    tokio::time::advance(NOTICE_EVERY + Duration::from_secs(1)).await;
    tick_settled(&supervisor, channel).await;
    assert!(fake.notices().is_empty());
    assert!(lock(&presence).last_notice_at.is_none());
    assert!(status(channel).unwrap()["unknown_notice"]["posted_at"].is_null());
    assert!(
        unknown_snapshots()
            .iter()
            .any(|snapshot| snapshot.channel_id == channel),
        "health reports a held Unknown whether or not input waits"
    );

    *lock(&fake.head) = Some(7);
    tick_settled(&supervisor, channel).await;
    assert!(fake.notices().is_empty());
    tokio::time::advance(Duration::from_secs(59)).await;
    tick_settled(&supervisor, channel).await;
    assert!(fake.notices().is_empty());
    tokio::time::advance(Duration::from_secs(1)).await;
    tick_settled(&supervisor, channel).await;
    assert_eq!(fake.notice_secs(), [1861]);
    tokio::time::advance(NOTICE_EVERY).await;
    tick_settled(&supervisor, channel).await;
    assert_eq!(fake.notice_secs(), [1861]);

    let last_notice = lock(&presence).last_notice_at;
    let posted = status(channel).unwrap()["unknown_notice"]["posted_at"].clone();
    *lock(&fake.head) = None;
    tokio::time::advance(NOTICE_EVERY).await;
    tick_settled(&supervisor, channel).await;
    *lock(&fake.head) = Some(8);
    tick_settled(&supervisor, channel).await;
    assert_eq!(fake.notice_secs(), [1861], "the same cause is noticed once");
    assert_eq!(lock(&presence).last_notice_at, last_notice);
    assert_eq!(
        status(channel).unwrap()["unknown_notice"]["posted_at"],
        posted
    );
    assert!(fake.kick_secs().is_empty(), "Unknown never wakes the queue");
}

#[tokio::test(start_paused = true)]
async fn unknown_with_only_a_token_notices_until_the_token_is_released() {
    let channel = 6_200_032;
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], UNKNOWN);
    fake.token.store(true, Ordering::SeqCst);
    let mut supervisor = Supervisor::new(fake.clone());
    supervisor.presence(channel);
    tick_settled(&supervisor, channel).await;
    tokio::time::advance(Duration::from_secs(59)).await;
    tick_settled(&supervisor, channel).await;
    assert!(fake.notices().is_empty());
    tokio::time::advance(Duration::from_secs(1)).await;
    tick_settled(&supervisor, channel).await;
    assert_eq!(fake.notice_secs(), [60]);
    tokio::time::advance(NOTICE_EVERY).await;
    tick_settled(&supervisor, channel).await;
    assert_eq!(fake.notice_secs(), [60]);

    fake.token.store(false, Ordering::SeqCst);
    tokio::time::advance(NOTICE_EVERY).await;
    tick_settled(&supervisor, channel).await;
    assert_eq!(fake.notice_secs(), [60]);
}

#[tokio::test(start_paused = true)]
async fn a_new_supervisor_over_an_idle_channel_stays_silent() {
    let channel = 6_200_005;
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], IDLE);
    let run = supervise(&fake);
    wait(120).await;
    run.abort();
    assert_eq!(fake.typed_secs(channel), Vec::<u64>::new());
    assert_eq!((fake.kick_secs(), fake.notices()), (vec![], vec![]));
    assert_eq!(typing_counts(channel), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn an_idle_queue_is_woken_only_on_the_transition() {
    let channel = 6_200_006;
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], BUSY);
    *lock(&fake.head) = Some(7);
    let run = supervise(&fake);
    wait(10).await;
    assert_eq!(fake.kick_secs(), Vec::<u64>::new(), "busy holds the queue");
    fake.set(channel, IDLE);
    wait(65).await;
    assert_eq!(fake.kick_secs(), [12]);
    fake.token.store(true, Ordering::SeqCst);
    wait(40).await;
    fake.token.store(false, Ordering::SeqCst);
    *lock(&fake.head) = None;
    wait(40).await;
    run.abort();
    assert_eq!(fake.kick_secs(), [12]);
    assert_eq!(status(channel).unwrap()["kickoffs_total"], 1);
}

#[tokio::test(start_paused = true)]
async fn an_unchanged_head_is_noticed_without_a_second_wake() {
    for (channel, blocked, words) in [
        (6_200_007, true, "Legacy TUI 판정에 막혀"),
        (6_200_008, false, "확인이 필요합니다"),
    ] {
        let _confirmed = TestConfirmation::new(channel);
        let fake = Fake::new(&[channel], IDLE);
        *lock(&fake.head) = Some(9);
        fake.gate_blocked.store(blocked, Ordering::SeqCst);
        let run = supervise(&fake);
        wait(31).await;
        assert!(status(channel).unwrap()["queue_held"]["reason"].is_null());
        wait(3).await;
        let reason = match blocked {
            true => "legacy_tui_gate",
            false => "unknown",
        };
        assert_eq!(status(channel).unwrap()["queue_held"]["reason"], reason);
        wait(125).await;
        run.abort();
        assert_eq!(fake.kick_secs().len(), 1);
        let notices = fake.notices();
        assert_eq!(notices.len(), 1, "{reason}");
        assert!(notices[0].1.contains(words), "{}", notices[0].1);
        assert!(
            notices[0].1.starts_with("-# ⚠️ ")
                && crate::services::discord::session_notice::is_inline(&notices[0].1),
            "the held notice must reach the provider effect as one subtext line: {}",
            notices[0].1
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_queue_left_on_disk_alone_is_woken_on_transition() {
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let channel = 6_200_016;
    let _confirmed = TestConfirmation::new(channel);
    let shared = crate::services::discord::make_shared_data_for_tests();
    leave_queue_on_disk(&shared.token_hash, channel, 31).await;
    let fake = Fake::new(&[channel], BUSY);
    *lock(&fake.live_mailbox) = Some(shared.clone());
    let run = supervise(&fake);
    wait(10).await;
    assert_eq!(fake.kick_secs(), Vec::<u64>::new(), "busy holds the queue");
    fake.set(channel, IDLE);
    wait(65).await;
    run.abort();
    assert_eq!(fake.kick_secs(), [12]);
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn an_owned_front_wakes_its_owner_once_at_the_idle_transition_and_never_by_time() {
    use crate::services::discord::queue_io::input_owner::admission::{
        Admission, AdmissionTicket, admit,
    };
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let channel = 6_200_017;
    let _confirmed = TestConfirmation::new(channel);
    let shared = crate::services::discord::make_shared_data_for_tests();
    let mailbox = shared.mailbox(ChannelId::new(channel));
    let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    let file = dir.join(format!("claude/presence-owner/{channel}.json"));
    mailbox
        .v2_adopt(file, "presence-owner".into())
        .await
        .unwrap();
    let original = serde_json::from_value(serde_json::json!({"author_id":7,"message_id":62_000_171,
        "channel_id":channel,"source_message_ids":[62_000_171],"queued_generation":1,"text":"owned"}))
    .unwrap();
    let admitted = admit(&mailbox, &original, AdmissionTicket::new()).await;
    assert!(matches!(admitted, Admission::Accepted(_)));
    let fake = Fake::new(&[channel], BUSY);
    *lock(&fake.live_mailbox) = Some(shared.clone());
    let run = supervise(&fake);
    wait(10).await;
    fake.set(channel, IDLE);
    let owner_wakes = || {
        lock(&fake.owner_wakes)
            .iter()
            .map(|w| w.1.as_secs())
            .collect::<Vec<_>>()
    };
    for at in [5, 2, 30, 60] {
        wait(at).await;
        assert_eq!(owner_wakes(), [0, 12], "{at}s more");
    }
    run.abort();
    assert_eq!(fake.kick_secs(), Vec::<u64>::new());
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn an_owned_front_joins_consecutive_self_started_turns_at_each_busy_spell() {
    use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let channel = 6_200_019;
    let _confirmed = TestConfirmation::new(channel);
    let shared = crate::services::discord::make_shared_data_for_tests();
    let mailbox = shared.mailbox(ChannelId::new(channel));
    let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    let file = dir.join(format!("claude/presence-busy/{channel}.json"));
    mailbox
        .v2_adopt(file, "presence-busy".into())
        .await
        .unwrap();
    let original = serde_json::from_value(serde_json::json!({"author_id":7,"message_id":62_000_191,
        "channel_id":channel,"source_message_ids":[62_000_191],"queued_generation":1,"text":"owned"}))
    .unwrap();
    let _ = admit(&mailbox, &original, AdmissionTicket::new()).await;
    let fake = Fake::new(&[channel], IDLE);
    *lock(&fake.live_mailbox) = Some(shared.clone());
    let run = supervise(&fake);
    for (observed, spell) in [(IDLE, 1), (BUSY, 30), (IDLE, 4), (BUSY, 30)] {
        fake.set(channel, observed);
        wait(spell).await;
    }
    run.abort();
    let wakes: Vec<u64> = lock(&fake.owner_wakes)
        .iter()
        .map(|w| w.1.as_secs())
        .collect();
    assert_eq!(wakes, [0, 3, 33, 36], "idle, busy, idle, busy");
    assert_eq!(fake.kick_secs(), Vec::<u64>::new());
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn the_live_presence_read_never_mints_a_mailbox_for_an_absent_channel() {
    use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let (bare, stored, owned) = (6_200_031_u64, 6_200_032_u64, 6_200_033_u64);
    let provider = ProviderKind::Claude;
    leave_queue_on_disk(&shared.token_hash, stored, 41).await;
    let mailbox = shared.mailbox(ChannelId::new(owned));
    let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    let file = dir.join(format!("claude/presence-read/{owned}.json"));
    mailbox
        .v2_adopt(file, "presence-read".into())
        .await
        .unwrap();
    let original =
        serde_json::from_value(serde_json::json!({"author_id":7,"message_id":62_000_331,
        "channel_id":owned,"source_message_ids":[62_000_331],"queued_generation":1,"text":"owned"}))
        .unwrap();
    let _ = admit(&mailbox, &original, AdmissionTicket::new()).await;
    let effects = LiveEffects {
        shared: shared.clone(),
        provider,
    };
    let mut observed = Vec::new();
    for channel in [bare, stored, owned] {
        let read = effects.mailbox(channel).await;
        let present = shared.mailbox_peek(ChannelId::new(channel)).is_some();
        observed.push((channel, read, present));
    }
    let expected = [
        (bare, (false, None, false), false),
        (stored, (false, Some(41), false), false),
        (owned, (false, Some(62_000_331), true), true),
    ];
    assert_eq!(observed, expected, "(channel, read, registry entry)");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_live_owner_wake_hands_the_queued_front_to_the_owner_drive() {
    use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let channel = ChannelId::new(6_200_018);
    let shared = crate::services::discord::make_shared_data_for_tests();
    let mailbox = shared.mailbox(channel);
    let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    let file = dir.join("claude/presence-live/6200018.json");
    mailbox
        .v2_adopt(file, "presence-live".into())
        .await
        .unwrap();
    let original =
        serde_json::from_value(serde_json::json!({"author_id":7,"message_id":62_000_181,
        "channel_id":channel.get(),"source_message_ids":[62_000_181],"queued_generation":1,
        "text":"owned"}))
        .unwrap();
    let _ = admit(&mailbox, &original, AdmissionTicket::new()).await;
    let granted =
        || mailbox.v2_request(|slot| Ok(slot.as_ref().unwrap().last_grant_number_for_test() != 0));
    assert!(!granted().await.unwrap(), "no grant before the wake");
    let effects = LiveEffects {
        shared: shared.clone(),
        provider: ProviderKind::Claude,
    };
    effects.wake_owner(channel.get());
    let mut handed = false;
    for _ in 0..100 {
        handed = granted().await.unwrap();
        if handed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(handed, "the owner drive granted its front");
}

#[tokio::test(start_paused = true)]
async fn a_slow_notice_holds_only_its_own_channel() {
    for (slow, fast, notice, duration) in [
        (6_200_014, 6_200_015, true, 70),
        (6_200_009, 6_200_010, false, 20),
    ] {
        let _confirmed = (TestConfirmation::new(slow), TestConfirmation::new(fast));
        let fake = Fake::new(&[slow, fast], BUSY);
        if notice {
            fake.set(slow, UNKNOWN);
            *lock(&fake.head) = Some(7);
            *lock(&fake.notice_delay) = Some(Duration::from_secs(30));
        } else {
            lock(&fake.typing_delay).insert(slow, Duration::from_secs(100));
        }
        let run = supervise(&fake);
        wait(duration).await;
        if notice {
            fake.set(fast, IDLE);
            wait(30).await;
            assert_eq!(fake.notice_secs(), [60]);
        } else {
            assert_eq!(fake.typed_secs(slow), [0]);
        }
        run.abort();
        assert!(run.await.unwrap_err().is_cancelled());
        assert_eq!(
            fake.typed_secs(fast),
            (0..duration)
                .step_by(TYPING_EVERY.as_secs() as usize)
                .collect::<Vec<_>>()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_overtaken_reading_is_never_published() {
    let channel = 6_200_011;
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], BUSY);
    *lock(&fake.head) = Some(3);
    fake.overtaken.store(true, Ordering::SeqCst);
    let run = supervise(&fake);
    wait(20).await;
    run.abort();
    assert_eq!(fake.typed_secs(channel), Vec::<u64>::new());
    let json = status(channel).unwrap();
    assert_eq!(
        (json["activity"].as_str(), json["generation"].as_u64()),
        (Some("unknown"), Some(0))
    );
}

#[tokio::test(start_paused = true)]
async fn only_confirmed_channels_are_supervised_and_reported() {
    let (confirmed, unconfirmed) = (6_200_012, 6_200_013);
    let provider = ProviderKind::Codex;
    register(&provider, &[confirmed, unconfirmed]);
    let _confirmed = TestConfirmation::new(confirmed);
    let listed = registered(&provider);
    assert!(listed.contains(&confirmed) && !listed.contains(&unconfirmed));
    let fake = Fake::new(&[confirmed], IDLE);
    let run = supervise(&fake);
    wait(1).await;
    run.abort();
    assert_eq!(status(unconfirmed), None);
    let json = status(confirmed).unwrap();
    let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    let expected = [
        "activity",
        "activity_since",
        "generation",
        "kickoffs_total",
        "observed_at",
        "process_started_at",
        "queue_held",
        "reason",
        "session",
        "source_id",
        "typing",
        "unknown_notice",
    ];
    assert_eq!(keys, expected);
    assert_eq!(
        (json["session"].as_str(), json["source_id"].as_str()),
        (Some("pane"), Some("/t.jsonl"))
    );
    let mut typing: Vec<_> = json["typing"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    typing.sort();
    assert_eq!(
        typing,
        ["last_error", "last_ok_at", "late_ok_total", "sent_ok_total"]
    );
}

#[test]
fn injection_hourglass_requires_registration_confirmation_and_a_running_supervisor() {
    let provider = ProviderKind::Unsupported("injection-observation-contract".into());
    let channel = 7_269_005;
    let confirmed = TestConfirmation::new(channel);
    let started = Started::new(&provider);
    assert!(
        !observes(&provider, channel),
        "confirmation alone must not register a channel"
    );
    register(&provider, &[channel]);
    assert!(observes(&provider, channel));
    drop(confirmed);
    assert!(
        !observes(&provider, channel),
        "registration alone must not confirm turn mode"
    );
    let _confirmed = TestConfirmation::new(channel);
    drop(started);
    assert!(
        !observes(&provider, channel),
        "a stopped supervisor cannot finish hourglasses"
    );
    lock(&REGISTERED).remove(provider.as_str());
}

#[tokio::test(start_paused = true)]
async fn a_channel_whose_binding_does_not_run_is_neither_supervised_nor_reported() {
    let channel = 6_200_041;
    let provider = ProviderKind::Unsupported("stopped-binding-scope".into());
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], UNKNOWN);
    let mut supervisor = Supervisor::new(fake.clone());
    supervisor.presence(channel);
    tick_settled(&supervisor, channel).await;
    tokio::time::advance(NOTICE_EVERY + Duration::from_secs(1)).await;
    tick_settled(&supervisor, channel).await;
    register(&provider, &[channel]);
    let reported = || unknown_snapshots().iter().any(|s| s.channel_id == channel);
    assert!(registered(&provider).contains(&channel) && reported());

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(
        serde_json::from_value(serde_json::json!({
            "server": {},
            "agents": [{
                "id": "stopped-agent",
                "name": "stopped",
                "channels": {"claude": {"id": channel.to_string(), "provider": "qwen"}},
            }],
        }))
        .unwrap(),
    );
    assert!(!registered(&provider).contains(&channel));
    assert!(!reported(), "a stopped binding leaves no health reason");
    lock(&REGISTERED).remove(provider.as_str());
}

#[tokio::test(start_paused = true)]
async fn a_channel_leaving_supervision_ends_its_worker_and_its_typing() {
    let channel = 6_200_042;
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], BUSY);
    let run = supervise(&fake);
    wait(TYPING_EVERY.as_secs() + 1).await;
    let typed = fake.typed_secs(channel);
    assert_eq!(typed, [0, TYPING_EVERY.as_secs()]);
    lock(&fake.channels).clear();
    wait(TYPING_EVERY.as_secs() * 3).await;
    run.abort();
    assert_eq!(fake.typed_secs(channel), typed);
}

#[cfg(unix)]
#[tokio::test]
async fn recorded_acp_presence_follows_only_the_current_destination() {
    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::db::dispatched_sessions::hosted_execution::test_support::owner;
    use crate::services::agy_acp::plan::RecordedStdio;
    use crate::services::agy_acp::relay::{
        Prefix, Record,
        launch::{RecordedObserver, RecordedRequest, RelayLaunch, prompt_recorded, serve},
        output::RecordedPrompt,
    };
    use crate::services::discord::turn_presence::supervisor::{snapshot, turn_busy};
    use crate::services::hosted_launch::HostedLaunchEndpoint;
    use crate::services::provider::CancelToken;
    use crate::services::session_host::ServerWitness;
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use tokio::sync::Notify;

    struct Progress(std::sync::Arc<Notify>);
    impl RecordedObserver for Progress {
        async fn discard(&mut self, _: &str) -> Result<(), String> {
            unreachable!()
        }
        async fn bind(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
        async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
            if prompt.output.body == "running" {
                self.0.notify_one();
            }
            Ok(())
        }
    }

    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let parent = 6_208_081;
    let child = parent + 1;
    let transcript = parent + 2;
    let _confirmed = TestConfirmation::new(transcript);
    let fake = Fake::new(&[transcript], BUSY);
    let mut supervisor = Supervisor::new(fake);
    supervisor.presence(transcript);
    tick_settled(&supervisor, transcript).await;
    let busy = |id: u64| turn_busy(Some(&id.to_string()));
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let start = |channel: u64, reason: &str| {
        let mut owner = owner(&channel.to_string());
        owner.provider = "antigravity".into();
        owner.runtime_root = root.path().display().to_string();
        let plan = RecordedStdio {
            logical_channel: parent,
            core: Some(crate::services::agy_acp::plan::RelayCore {
                endpoint: HostedLaunchEndpoint {
                    execution_node: owner.owner_node.clone(),
                    config_key: "fixture".into(),
                    socket_addr: root.path().join("absent").display().to_string(),
                    session_name: "fixture".into(),
                },
                witness: ServerWitness::for_test(1),
            }),
            owner,
            identity: SessionIdentityKind::DiscordChannel,
            execution_nonce: uuid::Uuid::new_v4(),
        };
        let agent = crate::services::agy_acp::Launch {
            program: "python3".into(),
            resolution: None,
            args: vec!["-u".into(), "-c".into(), r#"
import json, sys
sid = "7c9e6679-7425-40de-944b-e07fc1f90ae7"
def send(**fields):
    print(json.dumps(dict(jsonrpc="2.0", **fields)))
for line in sys.stdin:
    frame = json.loads(line)
    method = frame.get("method")
    if method == "initialize":
        send(id=1, result=dict(protocolVersion=1, agentCapabilities={}))
    elif method == "session/new":
        send(id=2, result=dict(sessionId=sid))
    elif method == "session/prompt":
        send(id="p", method="session/request_permission", params=dict(sessionId=sid, options=[dict(kind="allow_once", optionId="once")]))
    elif frame.get("id") == "p" and frame["result"]["outcome"]["optionId"] == "once":
        send(method="session/update", params=dict(sessionId=sid, update=dict(sessionUpdate="agent_message_chunk", content=dict(type="text", text="running"))))
    elif method == "session/cancel":
        send(id=3, result=dict(stopReason=sys.argv[1]))
    else:
        raise AssertionError(frame)
"#.into(), reason.into()],
            cwd: root.path().into(),
            env: vec![],
            unset_env: vec![],
        };
        let launch = RelayLaunch::prepare(
            &root.path().join("ar"),
            plan,
            &agent,
            "fixture".into(),
            std::path::Path::new("/bin/false"),
        )
        .unwrap();
        let spec = launch.dir().parent().unwrap().join("spec.json");
        let running = tokio::spawn(async move { serve(&spec, |_, _| {}).await });
        (
            launch,
            running,
            CancelToken::new(),
            Progress(std::sync::Arc::default()),
        )
    };
    let gate = OwnershipGate::default();
    let authority = (&gate, gate.acquired());
    let (a, task_a, stop_a, mut seen_a) = start(parent, "end_turn");
    let (b, task_b, stop_b, mut seen_b) = start(child, "cancelled");
    let (c, task_c, stop_c, mut seen_c) = start(parent, "refusal");
    let request = |channel: u64, token: &CancelToken| TurnKey {
        destination: channel.try_into().unwrap(),
        id: 19u64.try_into().unwrap(),
        nonce: token.turn_nonce().unwrap().parse().unwrap(),
    };
    let run = async |launch: &RelayLaunch, token: &CancelToken, seen: &mut Progress| {
        let input = RecordedRequest {
            key: request(launch.header().destination, token),
            prompt: "original",
            system: None,
            model: None,
            effort: None,
            fast: None,
            resume: None,
            cancel: Some(token),
            budget: WAIT_CAP,
        };
        prompt_recorded(launch, input, authority, seen)
            .await
            .unwrap();
    };
    let running_a = seen_a.0.clone();
    let running_b = seen_b.0.clone();
    let running_c = seen_c.0.clone();
    assert_eq!(busy(child), None);
    await_within(
        async {
            let first = run(&a, &stop_a, &mut seen_a);
            tokio::pin!(first);
            tokio::select! {
                () = &mut first => panic!("parent stopped before cancellation"),
                () = running_a.notified() => {}
            }
            tokio::join!(run(&b, &stop_b, &mut seen_b), async {
                running_b.notified().await;
                assert_eq!(busy(child), Some(true));
                assert_eq!(status(child).unwrap()["reason"], "working");
                assert_eq!(snapshot()[child.to_string()][0], "working");
                stop_b.publish_cancel("explicit_stop");
            });
            assert_eq!(busy(child), Some(false));
            assert_eq!(status(child).unwrap()["reason"], "idle");
            assert_eq!(busy(parent), Some(true));
            assert_eq!(busy(transcript), Some(true));
            tokio::join!(run(&c, &stop_c, &mut seen_c), async {
                running_c.notified().await;
                stop_a.publish_cancel("explicit_stop");
                first.await;
                assert_eq!(busy(parent), Some(true));
                stop_c.publish_cancel("explicit_stop");
            });
            assert_eq!(status(parent).unwrap()["reason"], "error");
            assert_eq!(busy(parent), Some(false));
            for (stop, expected) in [("end_turn", Some("done")), ("unrecognized", None)] {
                let (next, task, cancel, mut seen) = start(child, stop);
                let running = seen.0.clone();
                tokio::join!(run(&next, &cancel, &mut seen), async {
                    running.notified().await;
                    cancel.publish_cancel("explicit_stop");
                });
                assert_eq!(
                    status(child)
                        .as_ref()
                        .map(|s| s["reason"].as_str().unwrap()),
                    expected
                );
                assert_eq!(snapshot()[child.to_string()][0].as_str(), expected);
                task.abort();
            }
        },
        WAIT_CAP,
    )
    .await;
    for launch in [&a, &b, &c] {
        let mut prefix = Prefix::open(launch.dir(), launch.header()).unwrap();
        let end = prefix.durable_end().unwrap();
        let mut commands = Vec::new();
        while let Some(entry) = prefix.next_until(end).unwrap() {
            if let Record::Accepted { action, .. } = entry.record {
                let frame: serde_json::Value = serde_json::from_slice(&action.raw).unwrap();
                commands.push(frame["method"].as_str().unwrap_or("reply").to_owned());
            }
        }
        assert_eq!(
            commands,
            [
                "initialize",
                "session/new",
                "session/prompt",
                "reply",
                "session/cancel"
            ]
        );
    }
    gate.lost();
    assert_eq!(status(child), None);
    assert_eq!(busy(parent), None);
    for task in [task_a, task_b, task_c] {
        task.abort();
    }
}
