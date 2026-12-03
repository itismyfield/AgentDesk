use super::*;
use crate::services::discord::turn_view_reconciler as view;
use crate::test_support::wait::{WAIT_CAP, await_within};
use poise::serenity_prelude::{self as serenity, MessageId, UserId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn active_root() -> crate::config::TestRuntimeRootGuard {
    let root = crate::config::TestRuntimeRootGuard::new();
    let generation = discord::runtime_store::generation_path().unwrap();
    fs::create_dir_all(generation.parent().unwrap()).unwrap();
    fs::write(generation, "1").unwrap();
    root
}

async fn busy_active_arrival(rig: &IntakeRig, bot: bool) -> MessageId {
    let persistence =
        discord::queue_persistence_context(&rig.shared, &rig.shared.provider, rig.channel);
    assert_eq!(
        rig.mailbox
            .clear(persistence)
            .await
            .discarded_message_ids
            .len(),
        1
    );
    discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests(
        rig.channel,
        Some(Arc::new(|| {})),
    );
    assert!(
        rig.mailbox
            .try_start_turn(
                Arc::new(CancelToken::new()),
                UserId::new(7),
                MessageId::new(1_479_671_302_387_076_000 + rig.channel.get()),
            )
            .await
    );
    let (session, native) = {
        let core = rig.shared.core.lock().await;
        let session = core.sessions.get(&rig.channel).unwrap();
        (
            rig.shared
                .provider
                .build_tmux_session_name(session.channel_name.as_deref().unwrap()),
            session.session_id.clone(),
        )
    };
    let row = discord::inflight::InflightTurnState::new(
        rig.shared.provider.clone(),
        rig.channel.get(),
        None,
        1,
        1_479_671_302_387_076_000 + rig.channel.get(),
        0,
        "active fixture".into(),
        native,
        Some(session),
        Some(rig.transcript.display().to_string()),
        None,
        0,
    );
    let path = discord::inflight::inflight_runtime_root()
        .unwrap()
        .join(rig.shared.provider.as_str())
        .join(format!("{}.json", rig.channel.get()));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(&row).unwrap()).unwrap();
    let message_id = MessageId::new(1_479_671_302_387_077_000 + rig.channel.get());
    let mut message = discord_mock::user_message(
        message_id.get(),
        if bot {
            "DISPATCH: queued bot input"
        } else {
            PROMPT
        },
    );
    message.channel_id = rig.channel;
    message.guild_id = Some(serenity::GuildId::new(96_326_000_999));
    message.author.bot = bot;
    {
        let mut settings = rig.shared.settings.write().await;
        settings.owner_user_id = Some(message.author.id.get());
        settings.allow_all_users = true;
        settings.allowed_channel_ids = vec![rig.channel.get()];
        if bot {
            settings.allowed_bot_ids.push(message.author.id.get());
        }
    }
    rig.shared
        .restart
        .reconcile_done
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let data = Arc::new(discord::Data {
        shared: rig.shared.clone(),
        token: "test-token".into(),
        provider: rig.shared.provider.clone(),
    });
    let event = serenity::FullEvent::Message {
        new_message: message,
    };
    let ctx = rig.shared.http.cached_serenity_ctx.get().unwrap();
    await_within(
        Box::pin(discord::router::handle_event(ctx, &event, &data)),
        WAIT_CAP,
    )
    .await
    .unwrap();
    assert!(
        rig.trace.text().contains(if bot {
            "dispatch_guard"
        } else {
            "busy_active_turn"
        }),
        "{}",
        rig.trace.text()
    );
    assert_eq!(
        rig.state().await["items"].as_array().unwrap().len(),
        1,
        "{}",
        rig.trace.text()
    );
    message_id
}

fn active_message_ops(rig: &IntakeRig, message: MessageId) -> Vec<(char, bool)> {
    rig.shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target.message_id == message && op.target.channel_id == rig.channel)
        .map(|op| (op.emoji, op.add))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_active_success_has_only_one_plus_op() {
    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::single_marker::",
        "busy_active_success_has_only_one_plus_op"
    )) {
        return;
    }
    let _root = active_root();
    let rig = IntakeRig::new(8_113_101, true).await;
    let _gate = discord::router::busy_inject_support::open_gate(rig.channel.get());
    let message = busy_active_arrival(&rig, false).await;
    let (drive, mut settled) = rig.drive();
    discord::queue_io::input_owner::drive::wake(drive);
    assert_eq!(
        await_within(settled.recv(), WAIT_CAP).await.unwrap(),
        Ok(()),
        "{}",
        rig.trace.text()
    );
    assert_eq!(active_message_ops(&rig, message), [('➕', true)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_active_held_front_marks_non_merging_follower() {
    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::single_marker::",
        "busy_active_held_front_marks_non_merging_follower"
    )) {
        return;
    }
    let _root = active_root();
    let rig = IntakeRig::busy_with_screen(
        8_113_113,
        "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEnter to select · Esc to cancel\n".into(),
    )
    .await;
    let _gate = discord::router::busy_inject_support::open_gate(rig.channel.get());
    let first = busy_active_arrival(&rig, false).await;
    let (drive, mut settled) = rig.drive();
    discord::queue_io::input_owner::drive::wake(drive.clone());
    assert_eq!(
        await_within(settled.recv(), WAIT_CAP).await.unwrap(),
        Err("NotSent(\"Modal\")".into())
    );
    let second = MessageId::new(first.get() + 1);
    let mut message = discord_mock::user_message(second.get(), "non merging follower");
    message.channel_id = rig.channel;
    message.guild_id = Some(serenity::GuildId::new(96_326_000_999));
    message.author.id = UserId::new(8);
    message.message_reference = Some(serenity::MessageReference::from((rig.channel, first)));
    message.referenced_message = Some(Box::new(discord_mock::user_message(first.get(), PROMPT)));
    let data = Arc::new(discord::Data {
        shared: rig.shared.clone(),
        token: "test-token".into(),
        provider: rig.shared.provider.clone(),
    });
    let event = serenity::FullEvent::Message {
        new_message: message,
    };
    let ctx = rig.shared.http.cached_serenity_ctx.get().unwrap();
    await_within(
        Box::pin(discord::router::handle_event(ctx, &event, &data)),
        WAIT_CAP,
    )
    .await
    .unwrap();
    assert_eq!(rig.state().await["items"].as_array().unwrap().len(), 2);
    rig.mailbox
        .v2_request(|slot| {
            assert!(slot.as_ref().unwrap().followers().is_empty());
            Ok(())
        })
        .await
        .unwrap();
    discord::queue_io::input_owner::drive::wake(drive);
    assert_eq!(
        await_within(settled.recv(), WAIT_CAP).await.unwrap(),
        Err("NotSent(\"Modal\")".into())
    );
    assert_eq!(active_message_ops(&rig, first), [('📬', true)]);
    assert_eq!(active_message_ops(&rig, second), [('📬', true)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_active_reserved_sources_self_heal_skips_head_keeps_follower() {
    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::single_marker::",
        "busy_active_reserved_sources_self_heal_skips_head_keeps_follower"
    )) {
        return;
    }
    let _root = active_root();
    let rig = IntakeRig::new(8_113_115, true).await;
    let first = busy_active_arrival(&rig, false).await;
    let second = MessageId::new(first.get() + 1);
    rig.mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("owner")?;
        let mut follower = owner.snapshot.items[0].clone();
        follower.message_id = second.get();
        follower.author_id = 8;
        follower.source_message_ids = vec![second.get()];
        follower.source_message_queued_generations.clear();
        follower.source_text_segments.clear();
        let attempt = serde_json::from_value(json!({"nonce":"self-heal-reserved", "provider":"claude",
            "target":{"host":"tmux","owner":"fixture","root":"/test","execution_nonce":"fixture"},
            "source":{"kind":"existing","session_id":"fixture","transcript":"/test/fixture","file":[1,2],"offset":0}})).unwrap();
        let payload = serde_json::from_value(json!({"frame":"frame","digest":"digest","attribution":{}})).unwrap();
        owner.reserve(attempt, payload)?;
        assert!(owner.enqueue_fixture(&follower).map_err(String::from)?);
        assert_eq!(owner.snapshot.items.len(), 2);
        assert_eq!(owner.snapshot.head_injection.as_ref().unwrap().members().count(), 1);
        Ok(())
    }).await.unwrap();
    let data = discord::Data {
        shared: rig.shared.clone(),
        token: "test-token".into(),
        provider: rig.shared.provider.clone(),
    };
    let ctx = rig.shared.http.cached_serenity_ctx.get().unwrap();
    discord::router::busy_inject_support::self_heal_pending(ctx, &data, rig.channel, first).await;
    discord::router::busy_inject_support::self_heal_pending(ctx, &data, rig.channel, second).await;
    assert_eq!(
        active_message_ops(&rig, first),
        [('📬', true), ('📬', false)]
    );
    assert_eq!(active_message_ops(&rig, second), [('📬', true)]);
}

fn pause_next_load(rig: &IntakeRig) -> tokio::net::UnixListener {
    let socket = rig._tmux.root.path().join("input-barrier.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let script = rig._tmux.root.path().join("input-barrier.py");
    fs::write(
        &script,
        format!(
            "import socket\ns = socket.socket(socket.AF_UNIX)\ns.connect({})\ns.sendall(b'R')\ns.recv(1)\n",
            serde_json::to_string(&socket).unwrap()
        ),
    )
    .unwrap();
    let shim = rig._tmux.root.path().join("tmux");
    let original = fs::read_to_string(&shim).unwrap();
    let once = rig._tmux.root.path().join("input-barrier-used");
    let hook = format!(
        "case \"$*\" in *load-buffer*) if [ ! -e '{once}' ]; then : > '{once}'; python3 '{script}'; fi ;; esac\n",
        once = once.display(),
        script = script.display()
    );
    let wrapped = original.replacen("#!/bin/sh\n", &format!("#!/bin/sh\n{hook}"), 1);
    assert_ne!(wrapped, original);
    fs::write(shim, wrapped).unwrap();
    listener
}

fn reaction_ops(rig: &IntakeRig) -> Vec<(char, bool)> {
    rig.shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target.channel_id == rig.channel)
        .map(|op| (op.emoji, op.add))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_unconfirmed_has_only_one_question_op_and_recovers_without_pending() {
    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::single_marker::",
        "busy_unconfirmed_has_only_one_question_op_and_recovers_without_pending"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = IntakeRig::new(7_991_103, true).await;
    let _gate = discord::router::busy_inject_support::open_gate(rig.channel.get());
    let shim = rig._tmux.root.path().join("tmux");
    let original = fs::read_to_string(&shim).unwrap();
    fs::write(
        &shim,
        original.replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\ncase \"$*\" in *send-keys*Enter*) exit 1 ;; esac\n",
            1,
        ),
    )
    .unwrap();
    let (drive, mut settled) = rig.drive();
    discord::queue_io::input_owner::drive::wake(drive);
    let result = await_within(settled.recv(), WAIT_CAP).await.unwrap();
    assert!(
        result
            .as_ref()
            .is_err_and(|error| !effect::surely_unsent(error)),
        "{result:?}"
    );
    assert_eq!(reaction_ops(&rig), [('❓', true)]);
    assert_eq!(
        view::sweep_orphan_tui_anchor_reactions(&rig.shared, &rig.shared.provider).await,
        0
    );
    let persistence = discord::queue_dispatch::persistence_context(
        &rig.shared,
        &rig.shared.provider,
        rig.channel,
    );
    let queue = crate::services::turn_orchestrator::v2_queue(&persistence, rig.channel).unwrap();
    let registry = ChannelMailboxRegistry::default();
    let recovered = registry.handle(rig.channel);
    let history_path = queue.0.with_extension("recovered-history.json");
    let history =
        crate::services::tui_input::human_frame::history::v2::Registry::at(history_path.clone());
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64 + 86_400_000;
    assert_eq!(
        await_within(
            discord::queue_io::input_owner::recovery::recover(
                &recovered,
                queue,
                history,
                None,
                ("claude", rig.channel.get(), now)
            ),
            WAIT_CAP
        )
        .await,
        Ok(0)
    );
    let state = recovered
        .v2_request(|slot| slot.as_ref().ok_or("owner")?.json())
        .await
        .unwrap();
    assert_eq!(
        state["items"],
        json!([]),
        "uncertain input must not be resent"
    );
    assert_eq!(state["retained_inputs"].as_array().unwrap().len(), 1);
    assert_eq!(state["retained_inputs"][0]["reason"]["kind"], "unconfirmed");
    let projected: Value =
        serde_json::from_str(&fs::read_to_string(history_path).unwrap()).unwrap();
    assert_eq!(projected["passive"].as_array().unwrap().len(), 1);
    assert_eq!(projected["passive"][0]["state"], "retained");
    assert_eq!(
        projected["passive"][0]["registration"]["key"]["identity"],
        state["retained_inputs"][0]["input"]["identity"]
    );
    assert_eq!(reaction_ops(&rig), [('❓', true)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_crash_snapshot_before_first_key_preserves_the_accepted_original() {
    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::single_marker::",
        "busy_crash_snapshot_before_first_key_preserves_the_accepted_original"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = IntakeRig::new(7_991_105, true).await;
    let _gate = discord::router::busy_inject_support::open_gate(rig.channel.get());
    let listener = pause_next_load(&rig);
    let message = rig.state().await["items"][0]["message_id"]
        .as_u64()
        .unwrap();
    let (drive, mut settled) = rig.drive();
    discord::queue_io::input_owner::drive::wake(drive);
    let (mut control, _) = await_within(listener.accept(), WAIT_CAP).await.unwrap();
    assert_eq!(
        await_within(control.read_u8(), WAIT_CAP).await.unwrap(),
        b'R'
    );
    assert!(events(&rig.renderer).is_empty());
    assert!(reaction_ops(&rig).is_empty());
    let persistence = discord::queue_dispatch::persistence_context(
        &rig.shared,
        &rig.shared.provider,
        rig.channel,
    );
    let (path, namespace) =
        crate::services::turn_orchestrator::v2_queue(&persistence, rig.channel).unwrap();
    let snapshot = path.with_extension("crash.json");
    fs::copy(path, &snapshot).unwrap();
    let registry = ChannelMailboxRegistry::default();
    let recovered = registry.handle(rig.channel);
    let history_path = snapshot.with_extension("history.json");
    let history =
        crate::services::tui_input::human_frame::history::v2::Registry::at(history_path.clone());
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64 + 86_400_000;
    assert_eq!(
        await_within(
            discord::queue_io::input_owner::recovery::recover(
                &recovered,
                (snapshot, namespace),
                history,
                None,
                ("claude", rig.channel.get(), now)
            ),
            WAIT_CAP
        )
        .await,
        Ok(0)
    );
    let state = recovered
        .v2_request(|slot| slot.as_ref().ok_or("owner")?.json())
        .await
        .unwrap();
    let _: Value = serde_json::from_str(&fs::read_to_string(history_path).unwrap()).unwrap();
    let queued = state["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["message_id"] == message)
        .count();
    let retained = state["retained_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["input"]["original"]["message_id"] == message)
        .count();
    assert_eq!(
        queued + retained,
        1,
        "a crash keeps exactly one durable original: {state}"
    );
    assert!(reaction_ops(&rig).is_empty());
    await_within(control.write_all(b"G"), WAIT_CAP)
        .await
        .unwrap();
    assert_eq!(
        await_within(settled.recv(), WAIT_CAP).await.unwrap(),
        Ok(())
    );
    assert_eq!(reaction_ops(&rig), [('➕', true)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parent_gate_pre_injection_handback_without_route_keeps_mailbox_op() {
    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::single_marker::",
        "parent_gate_pre_injection_handback_without_route_keeps_mailbox_op"
    )) {
        return;
    }
    let _root = active_root();
    let rig = IntakeRig::new(8_113_121, true).await;
    let parent = rig.channel.get() + 100;
    rig.mock.unname_channel(rig.channel.get());
    rig.mock.name_channel(parent, "parent-gate");
    rig.mock.add_thread(rig.channel.get(), parent);
    let _gate = discord::router::busy_inject_support::open_gate(parent);
    rig.shared
        .restart
        .reconcile_done
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let _transition = rig
        .shared
        .session_transition_locks
        .lock(rig.channel)
        .lock_owned()
        .await;
    let (drive, mut settled) = rig.drive();
    discord::queue_io::input_owner::drive::wake(drive);
    assert_eq!(
        await_within(settled.recv(), WAIT_CAP).await.unwrap(),
        Err("NotSent(\"queued intake transition busy\")".into())
    );
    assert_eq!(rig.state().await["items"].as_array().unwrap().len(), 1);
    assert_eq!(reaction_ops(&rig), [('📬', true)]);
}
