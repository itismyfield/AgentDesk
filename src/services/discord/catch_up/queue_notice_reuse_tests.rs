use super::*;
use crate::domain::ids::UserId;
use crate::services::chat::ids;
use crate::services::chat::queue::input_admission::AdmissionTicket;
use crate::services::chat::queue::input_owner::ingress::{self, Hold, Original};

fn notice(channel_id: ChannelId, message_id: MessageId, to: MessageId) -> serenity::Message {
    let text = Hold::RestartRecovery.notice();
    let mut notice = discord_message(channel_id, message_id, CURRENT_BOT_ID, true, &text);
    notice.message_reference = Some(serenity::MessageReference::from((
        ids::sdk_channel(channel_id),
        ids::sdk_message(to),
    )));
    notice
}

async fn sweep(
    channel_id: ChannelId,
    checkpoint: MessageId,
    seen: Vec<serenity::Message>,
    claimed: bool,
) -> (Vec<EnqueueRecord>, Vec<u64>) {
    let fx = Fixture::new().await;
    let generation = crate::services::chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "7").unwrap();
    fx.seed_checkpoint(channel_id, checkpoint);
    let path = crate::services::chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join(&fx.shared.token_hash)
        .join(format!("{channel_id}.json"));
    let handle = fx.shared.mailbox(channel_id);
    handle
        .v2_adopt(path, format!("claude/{}", fx.shared.token_hash))
        .await
        .unwrap();
    let restart = &fx.shared.restart.reconcile_done;
    restart.store(false, std::sync::atomic::Ordering::SeqCst);
    let rest = crate::services::chat::state::test_rest::recording_mock;
    let (log, _rest) = rest(7_800_100, channel_id.get()).await;
    let history = std::iter::once(own_reply(channel_id, checkpoint)).chain(seen);
    let api = StrictApi::new(&fx.shared).with_history(channel_id, history.collect());
    fx.sweep(&api).await;
    let posts = || {
        log.lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "POST")
            .count()
    };
    assert_eq!(posts(), 0, "recovery admission does not publish a notice");
    let (ticket, item) = handle
        .v2_request(|slot| {
            slot.as_ref()
                .and_then(|owner| owner.front())
                .ok_or_else(|| "no recovered original".into())
        })
        .await
        .unwrap();
    assert_eq!(item.notice_claimed_for_test(), Some(claimed));
    let original = Original::with_ticket(item, AdmissionTicket::stored(&ticket.unwrap()));
    let held = || {
        ingress::held(
            &fx.shared,
            &handle,
            channel_id,
            &original,
            Hold::RestartRecovery,
        )
    };
    assert_eq!(held().await, !claimed);
    assert!(
        !held().await,
        "the same original never sends a second notice"
    );
    assert_eq!(posts(), usize::from(!claimed));
    let phase1 = api.fetch_log()[0].2.clone();
    (api.enqueue_log(), phase1)
}

#[tokio::test(flavor = "current_thread")]
async fn phase_one_recovery_reuses_this_bots_notice_reply_to_the_message() {
    let channel_id = ChannelId::new(7_800_101);
    let (checkpoint, q, posted) = (id(1, 400), id(2, 120), id(3, 100));
    for old in [
        None,
        Some("큐에 들어갔습니다"),
        Some("글을 보관했어요. 작업 창에서 질문에 답하면 자동으로 전달해요."),
    ] {
        let mut previous = notice(channel_id, posted, q);
        if let Some(text) = old {
            previous.content = text.into();
        } else {
            previous.embeds = serde_json::from_value(serde_json::json!([
                {"title":"전달 대기","color":0x3498DB,"description":previous.content}
            ]))
            .unwrap();
            previous.content.clear();
        }
        let seen = vec![human(channel_id, q), previous];
        let (enqueued, phase1) = sweep(channel_id, checkpoint, seen, true).await;
        assert_eq!(phase1, [posted.get(), q.get()], "phase 1 read both");
        assert_eq!(
            enqueued,
            [(q.get(), true, None)],
            "phase 1 recovers it once"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_notice_reply_to_another_message_does_not_silence_the_recovered_one() {
    let channel_id = ChannelId::new(7_800_103);
    let (checkpoint, q, posted) = (id(1, 400), id(2, 120), id(3, 100));
    let seen = vec![human(channel_id, q), notice(channel_id, posted, checkpoint)];
    let (enqueued, _) = sweep(channel_id, checkpoint, seen, false).await;
    assert_eq!(enqueued, [(q.get(), true, None)]);
}

#[tokio::test(flavor = "current_thread")]
async fn boot_checkpoint_holds_live_input_before_the_scan_and_recovers_older_input_first() {
    use chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    let fx = Fixture::new().await;
    let channel = ChannelId::new(7_800_105);
    let legacy = ChannelId::new(channel.get() + 2);
    #[cfg(unix)]
    let _ready = crate::services::chat::status::HostedReadyChannel::claude_many(&[
        channel.get(),
        legacy.get(),
    ]);
    let (checkpoint, missed, live) = (id(1, 400), id(2, 120), id(3, 10));
    let (old, new) = (id(4, 125), id(5, 15));
    let generation = chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "7").unwrap();
    fx.seed_checkpoint(channel, checkpoint);
    fx.seed_checkpoint(legacy, checkpoint);
    let path = chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join(&fx.shared.token_hash)
        .join(format!("{channel}.json"));
    let handle = fx.shared.mailbox(channel);
    handle
        .v2_adopt(path, format!("claude/{}", fx.shared.token_hash))
        .await
        .unwrap();
    let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
    let shared = fx.shared.clone();
    shared
        .restart
        .reconcile_done
        .store(false, Ordering::Release);
    let api = StrictApi::new(&shared)
        .with_history(
            channel,
            vec![own_reply(channel, checkpoint), human(channel, missed)],
        )
        .with_history(
            legacy,
            vec![own_reply(legacy, checkpoint), human(legacy, old)],
        );
    *api.before_scan.lock().unwrap() = Some(Box::pin(async move {
        assert!(!shared.catch_up_scan_in_progress.contains_key(&channel));
        assert!(ingress::restart_held(&shared, channel));
        assert!(!ingress::restart_held(
            &shared,
            ChannelId::new(channel.get() + 1)
        ));
        let request = live_request(channel, live, None);
        let held = ingress::intake(
            &shared,
            &ProviderKind::Claude,
            &request,
            Vec::new(),
            ingress::IntakeSource::Live,
        )
        .await;
        assert_eq!(held, Some(Intake::Accepted));
        assert!(ingress::restart_held(&shared, legacy));
        queue(&shared, &ProviderKind::Claude, legacy, new).await;
    }));
    let mut deps = CatchUpDeps::new(&api, &fx.shared, &fx.provider);
    deps.boot = Some(chat::recovery::boot::queued::register_candidates);
    run_catch_up_sweep(deps).await;
    let state = snapshot(&fx, channel).await;
    set_owner_wake_for_tests(channel, previous);
    assert!(!fx.shared.restart.reconcile_done.load(Ordering::Acquire));
    assert!(!fx.shared.channel_restart_recovery_pending(channel));
    assert_eq!(state["items"].as_array().unwrap().len(), 2);
    assert_eq!(state["items"][0]["message_id"], missed.get());
    assert_eq!(state["items"][1]["message_id"], live.get());
    let queued =
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&fx.shared, legacy).await;
    assert_eq!(
        queued
            .iter()
            .map(|item| item.message_id)
            .collect::<Vec<_>>(),
        [old, new]
    );
}

#[cfg(unix)]
struct RecoveryWakeHook(ChannelId);

#[cfg(unix)]
impl Drop for RecoveryWakeHook {
    fn drop(&mut self) {
        chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests(self.0, None);
    }
}

#[cfg(unix)]
fn recording_boot_delivery(
    shared: &Arc<SharedData>,
    channel: ChannelId,
) -> (
    RecoveryWakeHook,
    tokio::sync::mpsc::UnboundedReceiver<Vec<u64>>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    use chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    use chat::queue::input_owner::{
        drive::{self, Front, Handoff},
        effect::{Completion, Leaf, PreparedPayload},
        pump,
    };
    use chat::shared_state::RestartWork;
    use serde_json::json;

    let (sent, received) = tokio::sync::mpsc::unbounded_channel();
    let mailbox = shared.mailbox(channel);
    let for_effect = mailbox.clone();
    let provider = shared.provider.clone();
    let idle: Handoff = Arc::new(move |front: Front| {
        let (mailbox, sent) = (for_effect.clone(), sent.clone());
        let provider = provider.clone();
        Box::pin(async move {
            let claim = drive::claim_turn(&mailbox, front.1.message_id, &front)
                .await?
                .expect("production drive grants the original");
            let unit = std::iter::once(&claim.front().1)
                .chain(claim.followers())
                .collect::<Vec<_>>();
            let delivered = unit.iter().map(|item| item.message_id).collect::<Vec<_>>();
            let text = unit
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            let payload = PreparedPayload {
                frame: text.clone(),
                sources: Vec::new(),
                attempt: json!({"nonce":nonce,"provider":provider.as_str(),
                    "target":{"host":"herdr_core","owner":format!("boot-recovery-{channel}"),"root":"/boot-recovery",
                        "execution_nonce":nonce},
                    "source":{"kind":"pre_source","expected_session_id":null,
                        "expected_transcript":null,"binding_watermark":null}}),
            };
            let leaf: Leaf = Box::new(move |frame| {
                assert_eq!(frame, text);
                Ok(Completion::Submitted)
            });
            let clock = Arc::new(|| chrono::Utc::now().timestamp_millis().max(0) as u64);
            let completion =
                pump::submit_front(&mailbox, Some(claim), payload, clock, leaf).await?;
            completion.for_handoff()?;
            sent.send(delivered).unwrap();
            Ok(())
        })
    });
    let drive = chat::input::start::owner_drive_for_test(
        (mailbox, None),
        (shared.provider.clone(), channel.get()),
        idle,
        Some(shared.clone()),
    );
    let observed_both = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = observed_both.clone();
    let shared = shared.clone();
    let hook = move || {
        if shared.restart_work_in_scope(channel, RestartWork::History)
            && shared.restart_work_in_scope(channel, RestartWork::Owner)
        {
            observed.store(true, Ordering::Release);
        }
        drive::wake(drive.clone());
    };
    assert!(set_owner_wake_for_tests(channel, Some(Arc::new(hook))).is_none());
    (RecoveryWakeHook(channel), received, observed_both)
}

#[cfg(unix)]
async fn recovered_delivery_ids(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Vec<u64>>,
    expected: [MessageId; 3],
) {
    let mut actual = Vec::new();
    while actual.len() < expected.len() {
        actual.extend(
            crate::test_support::wait::await_within(rx.recv(), Duration::from_secs(10))
                .await
                .expect("owner drove the queue"),
        );
    }
    assert_eq!(actual, expected.map(MessageId::get));
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_recovery_releases_prioritized_channel_before_slow_peer_finishes() {
    use chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    use chat::recovery::boot::queued::{register_candidates, restore_queued_work};
    use chat::shared_state::RestartWork;
    use tokio::sync::oneshot;

    let mut fx = Fixture::new().await;
    Arc::get_mut(&mut fx.shared)
        .unwrap()
        .restart
        .current_generation = 8;
    let generation = chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "8").unwrap();
    let slow = ChannelId::new(7_800_110);
    let active = ChannelId::new(7_800_112);
    let recent = ChannelId::new(7_800_114);
    let front = ChannelId::new(7_800_116);
    let front_checkpoint = id(1, 120);
    let (slow_checkpoint, slow_old, slow_missed, slow_live) =
        (id(1, 420), id(2, 200), id(3, 100), id(4, 10));
    let (active_checkpoint, active_old, active_missed, active_live) =
        (id(1, 950), id(2, 250), id(3, 150), id(4, 30));
    fx.seed_checkpoint(slow, slow_checkpoint);
    fx.seed_checkpoint(active, active_checkpoint);
    fx.shared.last_message_ids.insert(recent, id(5, 2).get());
    fx.seed_checkpoint(front, front_checkpoint);
    write_v2_queue(&fx, front, id(2, 90));
    write_v2_queue(&fx, slow, slow_old);
    write_v2_queue(&fx, active, active_old);
    chat::agentdesk_config::write_bindings_for_test(
        fx.root.path(),
        serde_json::json!([{"id":"recent-boot", "name":"Recent boot", "provider":"claude",
            "channels":{"claude":{"id":recent.to_string()}}}]),
    );

    let (_rest_log, _rest) = chat::state::test_rest::recording_mock(7_800_200, active.get()).await;
    let (active_hook, mut active_deliveries, active_history_owner) =
        recording_boot_delivery(&fx.shared, active);
    let (slow_hook, mut slow_deliveries, _) = recording_boot_delivery(&fx.shared, slow);
    assert!(set_owner_wake_for_tests(front, Some(Arc::new(|| {}))).is_none());
    let front_hook = RecoveryWakeHook(front);
    fx.shared
        .restart
        .reconcile_done
        .store(false, Ordering::Release);
    let http = crate::services::chat::outbound::bot_http::bot(&fx.shared.http).unwrap();
    let api = StrictApi::new(&fx.shared)
        .with_history(
            active,
            vec![
                own_reply(active, active_checkpoint),
                human(active, active_old),
                human(active, active_missed),
                human(active, active_live),
            ],
        )
        .with_history(
            slow,
            vec![
                own_reply(slow, slow_checkpoint),
                human(slow, slow_old),
                human(slow, slow_missed),
                human(slow, slow_live),
            ],
        )
        .with_history(front, vec![own_reply(front, front_checkpoint)])
        .with_history(recent, vec![own_reply(recent, id(1, 900))]);
    let shared = fx.shared.clone();
    *api.before_scan.lock().unwrap() = Some(Box::pin(async move {
        let concurrent = StrictApi::new(&shared);
        chat::catch_up::catch_up_missed_messages_with_api(&concurrent, &shared, &shared.provider)
            .await;
        assert!(
            concurrent
                .fetch_log()
                .iter()
                .all(|(id, _, _)| *id != active && *id != slow)
        );
        for (channel, live) in [(active, active_live), (slow, slow_live)] {
            assert!(shared.restart_work_in_scope(channel, RestartWork::History));
            assert!(ingress::restart_held(&shared, channel));
            let result = ingress::intake(
                &shared,
                &shared.provider,
                &live_request(channel, live, None),
                vec![],
                ingress::IntakeSource::Live,
            )
            .await;
            assert_eq!(result, Some(Intake::Accepted));
        }
    }));
    let (blocked, at_barrier) = oneshot::channel();
    let (release, continue_scan) = oneshot::channel();
    *api.before_fetch.lock().unwrap() = Some((
        slow,
        Box::pin(async move {
            blocked.send(()).unwrap();
            continue_scan.await.unwrap();
        }),
    ));
    let gateway = super::super::scanner_progress_tests::gateway(
        &[(front, Some(id(2, 90))), (slow, Some(slow_missed))],
        &[],
    );
    let recovery = chat::catch_up::boot_catch_up_with_api(
        &http,
        &gateway,
        &fx.shared,
        &fx.provider,
        register_candidates,
        &api,
        restore_queued_work(&fx.shared, &fx.provider),
    );
    tokio::pin!(recovery);
    let verify = async {
        at_barrier.await.unwrap();
        assert_eq!(api.fetch_log().first().map(|entry| entry.0), Some(front));
        assert!(
            !fx.shared.channel_restart_recovery_pending(active),
            "live input during the scan must release its channel before the slow peer"
        );
        assert!(active_history_owner.load(Ordering::Acquire));
        assert!(!fx.shared.restart.reconcile_done.load(Ordering::Acquire));
        assert!(!ingress::restart_held(&fx.shared, active));
        assert!(fx.shared.channel_restart_recovery_pending(slow));
        assert!(ingress::restart_held(&fx.shared, slow));
        recovered_delivery_ids(
            &mut active_deliveries,
            [active_old, active_missed, active_live],
        )
        .await;
        assert!(matches!(
            slow_deliveries.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(
            snapshot(&fx, slow).await["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["message_id"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [slow_old.get(), slow_live.get()],
        );
    };
    tokio::select! {
        () = verify => {}
        _ = &mut recovery => panic!("boot passed the slow channel's barrier"),
        _ = tokio::time::sleep(Duration::from_secs(10)) => panic!("the active channel did not deliver while the slow peer was blocked"),
    }
    release.send(()).unwrap();
    recovery.await;
    assert!(!fx.shared.channel_restart_recovery_pending(slow));
    tokio::time::timeout(
        Duration::from_secs(10),
        recovered_delivery_ids(&mut slow_deliveries, [slow_old, slow_missed, slow_live]),
    )
    .await
    .unwrap();
    assert_eq!(accepted(&api), [active_missed.get(), slow_missed.get()]);
    assert!(
        active_deliveries.try_recv().is_err(),
        "the slow peer must not replay the active queue"
    );
    for channel in [active, slow] {
        assert!(
            snapshot(&fx, channel).await["items"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        api.bindings
            .lock()
            .unwrap()
            .iter()
            .filter(|channel| **channel == recent)
            .count(),
        1
    );
    assert_eq!(
        api.fetch_log()
            .iter()
            .filter(|(channel, _, _)| *channel == recent)
            .map(|(_, request, _)| *request)
            .collect::<Vec<_>>(),
        [CatchUpFetchRequest::new(50)],
    );
    drop((active_hook, slow_hook, front_hook));
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn provider_switch_delivers_live_and_recovered_input_once_without_replaying_previous_input() {
    use super::super::scanner_progress_tests::gateway;
    use chat::recovery::boot::queued::{register_candidates, restore_queued_work};
    use chat::status::HostedReadyChannel;

    let mut fx = Fixture::new().await;
    let channel = ChannelId::new(id(1, 3600).get());
    let (first, reply, live) = (id(2, 120), id(3, 90), id(4, 30));
    let (_log, _rest) = chat::state::test_rest::recording_mock(7_800_401, channel.get()).await;
    for (provider, expected) in [(ProviderKind::Claude, first), (ProviderKind::Codex, live)] {
        let _generation =
            chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
        fx.provider = provider;
        write_role_map(fx.root.path(), &fx.provider, channel);
        fx.restart().await;
        let _ready = if expected == first {
            HostedReadyChannel::claude(channel.get())
        } else {
            HostedReadyChannel::codex(channel.get())
        };
        let (_hook, mut deliveries, _) = recording_boot_delivery(&fx.shared, channel);
        let mut api = StrictApi::new(&fx.shared).with_history(channel, vec![human(channel, first)]);
        if expected == live {
            api = api.with_history(
                channel,
                vec![foreign_bot(channel, reply), human(channel, live)],
            );
            let shared = fx.shared.clone();
            *api.before_fetch.lock().unwrap() = Some((
                channel,
                Box::pin(async move {
                    let sent = ingress::intake(
                        &shared,
                        &shared.provider,
                        &live_request(channel, live, None),
                        vec![],
                        ingress::IntakeSource::Live,
                    )
                    .await;
                    assert_eq!(sent, Some(Intake::Accepted));
                }),
            ));
        }
        let http = chat::outbound::bot_http::bot(&fx.shared.http).unwrap();
        chat::catch_up::boot_catch_up_with_api(
            &http,
            &gateway(&[(channel, Some(expected))], &[]),
            &fx.shared,
            &fx.provider,
            register_candidates,
            &api,
            restore_queued_work(&fx.shared, &fx.provider),
        )
        .await;
        assert!(api.before_fetch.lock().unwrap().is_none());
        let sent =
            crate::test_support::wait::await_within(deliveries.recv(), Duration::from_secs(10))
                .await;
        assert_eq!(sent, Some(vec![expected.get()]));
        fx.sweep(&api).await;
        assert!(deliveries.try_recv().is_err());
        assert!(queued_sources(&fx.shared, channel).await.is_empty());
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_delivers_an_unsaved_thread_message_before_the_later_one_saved_ahead_of_it() {
    use chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    use chat::recovery::boot::queued::{register_candidates, restore_queued_work};
    use chat::runtime_store::allocate_and_publish_process_generation_for_tests as boot;
    use chat::status::HostedReadyChannel;

    let mut fx = Fixture::new().await;
    fx.provider = ProviderKind::Codex;
    let thread = ChannelId::new(7_800_190);
    chat::session_runtime::remember_thread_parent_for_tests(thread, ChannelId::new(7_800_191));
    let _ready = HostedReadyChannel::codex(thread.get());
    let (checkpoint, first, unsaved, later) = (id(1, 400), id(2, 40), id(3, 39), id(4, 38));

    let _old_process = boot(true);
    fx.restart().await;
    assert!(set_owner_wake_for_tests(thread, Some(Arc::new(|| {}))).is_none());
    for sent in [first, later] {
        let saved = ingress::intake(
            &fx.shared,
            &fx.provider,
            &live_request(thread, sent, None),
            vec![],
            ingress::IntakeSource::Live,
        )
        .await;
        assert_eq!(saved, Some(Intake::Accepted));
    }
    set_owner_wake_for_tests(thread, None);
    fx.shared.mailboxes.remove_fixture_for_test(thread);

    let _new_process = boot(true);
    fx.restart().await;
    fx.shared
        .restart
        .reconcile_done
        .store(false, Ordering::Release);
    fx.seed_checkpoint(thread, checkpoint);
    let (_log, _rest) = chat::state::test_rest::recording_mock(7_800_400, thread.get()).await;
    let (_hook, mut deliveries, _) = recording_boot_delivery(&fx.shared, thread);
    let sent = [first, unsaved, later].map(|message| human(thread, message));
    let history = std::iter::once(own_reply(thread, checkpoint)).chain(sent);
    let api = StrictApi::new(&fx.shared).with_history(thread, history.collect());
    let http = crate::services::chat::outbound::bot_http::bot(&fx.shared.http).unwrap();
    chat::catch_up::boot_catch_up_with_api(
        &http,
        &super::super::scanner_progress_tests::gateway(&[], &[(thread, Some(later))]),
        &fx.shared,
        &fx.provider,
        register_candidates,
        &api,
        restore_queued_work(&fx.shared, &fx.provider),
    )
    .await;

    assert_eq!(accepted(&api), [unsaved.get()]);
    recovered_delivery_ids(&mut deliveries, [first, unsaved, later]).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_delivers_a_channels_inputs_in_order_while_another_owner_recovery_is_stuck() {
    use crate::services::tui_o::{channel_policy::BootChannels, cutover};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    use chat::recovery::boot::queued::{register_candidates, restore_queued_work};
    use chat::runtime_store::allocate_and_publish_process_generation_for_tests as next_process;

    let node = crate::services::platform::SELF_INSTANCE_ID.get();
    let node = node.map_or("boot-order", String::as_str);
    for (base, provider, threaded) in [
        (7_800_510, ProviderKind::Claude, false),
        (7_800_520, ProviderKind::Codex, false),
        (7_800_530, ProviderKind::Antigravity, false),
        (7_800_540, ProviderKind::Claude, true),
    ] {
        let [slow, target] = [base, base + 1].map(ChannelId::new);
        let mut fx = Fixture::new().await;
        fx.provider = provider.clone();
        if threaded {
            chat::session_runtime::remember_thread_parent_for_tests(target, slow);
        }
        let mut config = crate::config::Config::default();
        config.cluster.enabled = true;
        config.cluster.instance_id = Some(node.into());
        let boot = BootChannels::validate(&config).unwrap();
        let _boot = cutover::test_override::force_boot(boot);
        let (checkpoint, held, missed, live) = (id(1, 400), id(2, 120), id(3, 40), id(4, 10));
        let send = async |shared: &Arc<SharedData>, channel, message| {
            let request = live_request(channel, message, None);
            let source = ingress::IntakeSource::Live;
            let sent = ingress::intake(shared, &shared.provider, &request, vec![], source).await;
            assert_eq!(sent, Some(Intake::Accepted));
        };
        let _old_process = next_process(true);
        fx.restart().await;
        for channel in [slow, target] {
            let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
            send(&fx.shared, channel, held).await;
            set_owner_wake_for_tests(channel, previous);
            fx.shared.mailboxes.remove_fixture_for_test(channel);
        }

        let _new_process = next_process(true);
        fx.restart().await;
        let shared = fx.shared.clone();
        shared
            .restart
            .reconcile_done
            .store(false, Ordering::Release);
        fx.seed_checkpoint(slow, checkpoint);
        fx.seed_checkpoint(target, checkpoint);
        let (_log, _rest) = chat::state::test_rest::recording_mock(base + 2, target.get()).await;
        let (_hook, mut deliveries, _) = recording_boot_delivery(&shared, target);
        let (_slow_hook, mut slow_deliveries, _) = recording_boot_delivery(&shared, slow);
        let history = |channel| {
            let sent = [held, missed, live].map(|message| human(channel, message));
            std::iter::once(own_reply(channel, checkpoint))
                .chain(sent)
                .collect()
        };
        let api = StrictApi::new(&shared)
            .with_history(slow, history(slow))
            .with_history(target, history(target));
        let receiving = shared.clone();
        *api.before_fetch.lock().unwrap() = Some((
            target,
            Box::pin(async move { send(&receiving, target, live).await }),
        ));
        let stuck = cutover::boot_snapshot()
            .unwrap()
            .lock_execution_refresh(slow.get())
            .await;
        let http = chat::outbound::bot_http::bot(&shared.http).unwrap();
        let gateway = super::super::scanner_progress_tests::gateway(
            &[(slow, Some(live)), (target, Some(live))],
            &[],
        );
        let recovery = chat::catch_up::boot_catch_up_with_api(
            &http,
            &gateway,
            &shared,
            &fx.provider,
            register_candidates,
            &api,
            restore_queued_work(&shared, &fx.provider),
        );
        let ordered = async |channel, deliveries: &mut _| {
            if provider != ProviderKind::Antigravity {
                return recovered_delivery_ids(deliveries, [held, missed, live]).await;
            }
            while shared.channel_restart_recovery_pending(channel) {
                tokio::task::yield_now().await;
            }
            assert_eq!(queued_sources(&shared, channel).await, [held, missed, live]);
        };
        let verify = async {
            ordered(target, &mut deliveries).await;
            assert!(shared.channel_restart_recovery_pending(slow));
            assert!(slow_deliveries.try_recv().is_err());
            drop(stuck);
        };
        await_within(async { tokio::join!(recovery, verify) }, WAIT_CAP).await;
        ordered(slow, &mut slow_deliveries).await;
        assert!(deliveries.try_recv().is_err());
        let waiting = queued_sources(&shared, target).await;
        fx.sweep(&api).await;
        assert_eq!(queued_sources(&shared, target).await, waiting);
        assert!(deliveries.try_recv().is_err());
        assert!(slow_deliveries.try_recv().is_err());
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_native_owner_without_inflight_file_releases_history_before_idle() {
    use crate::services::turn_orchestrator::native_settlement::{
        AttemptId, Command, Frame, FrameHash, SettlementEvent, Ticket, boot::ActivationRoot,
    };
    use chat::shared_state::{ChannelOwners, RestartWork};

    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let mut fx = Fixture::new().await;
        fx.provider = provider.clone();
        Arc::get_mut(&mut fx.shared).unwrap().provider = provider.clone();
        let (active, idle) = (ChannelId::new(7_800_128), ChannelId::new(7_800_126));
        fx.seed_checkpoint(active, id(1, 120));
        fx.seed_checkpoint(idle, id(2, 30));
        let base = fx.root.path().canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let namespace = format!("{}/{}", provider.as_str(), fx.shared.token_hash);
        let activate = || ActivationRoot::activate(&authority, &base, &namespace).unwrap();
        {
            let root = activate();
            for channel in [active, idle] {
                let mut owner = root.open(channel.get()).unwrap();
                let attempt = AttemptId {
                    namespace: namespace.clone(),
                    key: channel.to_string(),
                };
                let epoch = owner.settlement().epoch();
                owner
                    .apply(
                        epoch,
                        SettlementEvent::Plan {
                            attempt: attempt.clone(),
                            ticket: Ticket {
                                input: channel.get(),
                                generation: 1,
                            },
                            frame: Frame {
                                hash: FrameHash::Sha256([1; 32]),
                                offset: 0,
                            },
                            attribution: None,
                        },
                    )
                    .unwrap();
                owner.wait_commit().unwrap();
                if channel == idle {
                    owner
                        .apply(
                            epoch,
                            SettlementEvent::Attempt {
                                attempt,
                                command: Command::MarkNotSent,
                            },
                        )
                        .unwrap();
                    owner.wait_commit().unwrap();
                }
            }
        }
        let owners = ChannelOwners::new(activate()).unwrap();
        if provider == ProviderKind::Codex {
            owners.channel(active.get()).await.unwrap();
        }
        assert!(fx.shared.restart.native_channel_owners.set(owners).is_ok());
        let api = StrictApi::new(&fx.shared);
        let shared = fx.shared.clone();
        *api.before_fetch.lock().unwrap() = Some((
            idle,
            Box::pin(async move {
                assert!(!shared.restart_work_in_scope(active, RestartWork::History));
                assert!(shared.restart_work_in_scope(idle, RestartWork::History));
            }),
        ));
        let mut deps = CatchUpDeps::new(&api, &fx.shared, &provider);
        deps.boot = Some(chat::recovery::boot::queued::register_candidates);
        run_catch_up_sweep(deps).await;
        let mut order: Vec<_> = api.fetch_log().into_iter().map(|entry| entry.0).collect();
        order.dedup();
        assert_eq!(order, [active, idle]);
        let owners = fx.shared.restart.native_channel_owners.get().unwrap();
        assert!(owners.opened(idle.get()).is_none());
        assert_eq!(
            owners.opened(active.get()).is_some(),
            provider == ProviderKind::Codex
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_promotes_live_human_during_scan_without_replaying_queue_or_promoting_bot() {
    use chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    let fx = Fixture::new().await;
    let (first, idle, late, bot) = (
        ChannelId::new(7_800_130),
        ChannelId::new(7_800_132),
        ChannelId::new(7_800_134),
        ChannelId::new(7_800_136),
    );
    let (missed, live) = (id(5, 40), id(6, 10));
    let generation = chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "7").unwrap();
    let mut api = StrictApi::new(&fx.shared);
    for (channel, checkpoint) in [
        (first, id(1, 20)),
        (idle, id(2, 60)),
        (late, id(3, 100)),
        (bot, id(4, 130)),
    ] {
        fx.seed_checkpoint(channel, checkpoint);
        let mut history = vec![own_reply(channel, checkpoint)];
        if channel == late {
            history.extend([human(late, missed), human(late, live)]);
        }
        api = api.with_history(channel, history);
    }
    let mut hooks = Vec::new();
    for channel in [late, bot] {
        let path = write_v2_file(&fx, channel, [], [], []);
        fx.shared
            .mailbox(channel)
            .v2_adopt(path, format!("claude/{}", fx.shared.token_hash))
            .await
            .unwrap();
        assert!(set_owner_wake_for_tests(channel, Some(Arc::new(|| {}))).is_none());
        hooks.push(RecoveryWakeHook(channel));
    }
    fx.shared
        .settings
        .write()
        .await
        .allowed_bot_ids
        .push(INFO_BOT_ID);
    use super::super::super::super::clock::{CatchUpClock, SystemClock};

    struct FirstGap(Mutex<Option<BoxFuture<'static, ()>>>);

    impl CatchUpClock for FirstGap {
        fn sample(&self) -> (chrono::DateTime<chrono::Utc>, Instant) {
            SystemClock.sample()
        }

        fn scan_gap(&self, _: Duration) -> BoxFuture<'_, ()> {
            self.0
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Box::pin(std::future::ready(())))
        }
    }

    let shared = fx.shared.clone();
    let clock = FirstGap(Mutex::new(Some(Box::pin(async move {
        for channel in [bot, late, late] {
            assert!(ingress::restart_held(&shared, channel));
            let mut request = live_request(channel, live, None);
            if channel == bot {
                request.request_owner = UserId::new(INFO_BOT_ID);
            }
            assert_eq!(
                ingress::intake(
                    &shared,
                    &shared.provider,
                    &request,
                    vec![],
                    ingress::IntakeSource::Live
                )
                .await,
                Some(Intake::Accepted)
            );
        }
    }))));
    let mut deps = CatchUpDeps::new(&api, &fx.shared, &fx.provider).with_clock(&clock);
    deps.boot = Some(chat::recovery::boot::queued::register_candidates);
    run_catch_up_sweep(deps).await;
    let mut seen = std::collections::HashSet::new();
    let order: Vec<_> = api
        .fetch_log()
        .into_iter()
        .map(|entry| entry.0)
        .filter(|id| seen.insert(*id))
        .collect();
    assert_eq!(order, [first, late, idle, bot]);
    assert_eq!(
        snapshot(&fx, late).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["message_id"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [missed.get(), live.get()]
    );
    let bot_queue = snapshot(&fx, bot).await;
    let items = bot_queue["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["message_id"].as_u64(), Some(live.get()));
    drop(hooks);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_runs_a_new_threads_missed_input_before_reading_unproven_channels() {
    use super::super::scanner_progress_tests::gateway;
    let fx = Fixture::new().await;
    let generation = chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "7").unwrap();
    let thread = ChannelId::new(7_800_150);
    let unproven: Vec<_> = (0..26).map(|n| ChannelId::new(7_800_160 + n)).collect();
    let (quiet, missed) = (id(1, 20), id(2, 40));
    chat::agentdesk_config::write_bindings_for_test(
        fx.root.path(),
        serde_json::json!([{"id":"new-thread", "name":"New thread", "provider":"claude",
            "channels":{"claude":{"id":thread.to_string()}}}]),
    );
    let mut api = StrictApi::new(&fx.shared).with_history(thread, vec![human(thread, missed)]);
    for &channel in &unproven {
        fx.seed_checkpoint(channel, quiet);
        api = api.with_history(channel, vec![own_reply(channel, quiet)]);
    }
    let path = write_v2_file(&fx, thread, [], [], []);
    fx.shared
        .mailbox(thread)
        .v2_adopt(path, format!("claude/{}", fx.shared.token_hash))
        .await
        .unwrap();
    let (rest, _rest) = chat::state::test_rest::recording_mock(7_800_300, thread.get()).await;
    let (_hook, mut deliveries, _) = recording_boot_delivery(&fx.shared, thread);
    let (returned, deliveries_after) = tokio::sync::oneshot::channel();
    let shared = fx.shared.clone();
    *api.before_fetch.lock().unwrap() = Some((
        unproven[0],
        Box::pin(async move {
            let ran = tokio::time::timeout(Duration::from_secs(10), deliveries.recv()).await;
            assert_eq!(
                ran.ok().flatten(),
                Some(vec![missed.get()]),
                "the missed input waited for an unproven channel"
            );
            let reactions = shared.turn_view_reconciler.ops();
            let first = reactions.first().expect("the missed input got a reaction");
            assert_eq!(
                (first.target.message_id, first.emoji, first.add),
                (missed, '⏳', true)
            );
            returned.send(deliveries).unwrap();
        }),
    ));
    let http = crate::services::chat::outbound::bot_http::bot(&fx.shared.http).unwrap();
    chat::catch_up::boot_catch_up_with_api(
        &http,
        &gateway(&[], &[(thread, Some(missed))]),
        &fx.shared,
        &fx.provider,
        chat::recovery::boot::queued::register_candidates,
        &api,
        std::future::ready(()),
    )
    .await;

    assert_eq!(accepted(&api), [missed.get()]);
    assert!(deliveries_after.await.unwrap().try_recv().is_err());
    assert!(
        rest.lock()
            .unwrap()
            .iter()
            .all(|(method, _)| method != "POST")
    );
    let fetched: HashSet<_> = api.fetch_log().into_iter().map(|entry| entry.0).collect();
    assert_eq!(fetched.len(), unproven.len() + 1);
}
