//! A durable queue owner and exact native no-key proof recovered by the actual boot retry.
use super::*;

#[test]
fn boot_adopt_transient_sync_failure_retries_and_sends_without_new_ingress() {
    boot_retry_sends(false);
}

#[test]
fn boot_retry_reproves_native_no_key_on_live_pane_and_sends_without_new_ingress() {
    boot_retry_sends(true);
}

fn boot_retry_sends(native: bool) {
    use crate::services::discord::queue_io::cancel_backstop_test_support as wake;
    use crate::services::discord::runtime_store::durable_publish::flush_probe::{
        Plan, Step, Watch,
    };
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    use crate::services::discord::turn_finalizer::native_prepare;
    use crate::services::tui_input::human_frame::history::v2::Registry;
    use crate::services::turn_orchestrator::v2_queue;
    use poise::serenity_prelude::ChannelId;
    use std::sync::atomic::Ordering;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let id = 7_275_600 + u64::from(native) * 2;
    let (channel, other) = (ChannelId::new(id), ChannelId::new(id + 1));
    let mut rig = rig(
        &format!("oi-boot-retry-{id}"),
        id,
        "normal",
        view("", false),
        IDLE,
    );
    let mut shared = {
        let _entered = rig.runtime.enter();
        crate::services::discord::make_shared_data_for_tests()
    };
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    shared
        .restart
        .reconcile_done
        .store(false, Ordering::Release);
    let provider = ProviderKind::Claude;
    let config = crate::runtime_layout::config_file_path(&crate::config::runtime_root().unwrap());
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, format!(
        "server:\n  port: 8791\nagents:\n  - id: retry\n    name: retry\n    provider: claude\n    channels:\n      claude: {{ id: '{id}' }}\n  - id: other\n    name: other\n    provider: claude\n    channels:\n      claude: {{ id: '{}' }}\n",
        other.get()
    )).unwrap();
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_channel(id);
    mock.allow_channel(other.get());
    let (proxy, gateway, server) = rig.runtime.block_on(discord_mock::start(mock.clone()));
    let context = rig
        .runtime
        .block_on(discord_mock::serenity_context(proxy, gateway));
    let http = context.http.clone();
    shared.http.cached_serenity_ctx.set(context).unwrap();

    let persistence = crate::services::discord::queue_dispatch::persistence_context;
    let (path, namespace) = v2_queue(&persistence(&shared, &provider, channel), channel).unwrap();
    let runtime_root = crate::services::discord::runtime_store::runtime_root().unwrap();
    let history = Registry::at(runtime_root.join("injected_frames.json"));
    let refused = rig.runtime.block_on(async {
        let before = ChannelMailboxRegistry::default();
        let handle = before.handle(channel);
        handle
            .v2_adopt(path.clone(), namespace.clone())
            .await
            .unwrap();
        let x = if native {
            Some(boot_native_refusal(&rig, &handle, &history, &namespace).await)
        } else {
            None
        };
        assert!(matches!(
            admit(&handle, &rig.original, AdmissionTicket::new()).await,
            crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
        ));
        let other_handle = before.handle(other);
        let (path, ns) = v2_queue(&persistence(&shared, &provider, other), other).unwrap();
        other_handle.v2_adopt(path, ns).await.unwrap();
        let mut following = rig.original.clone();
        following.message_id += 1;
        following.channel_id = Some(other.get());
        following.source_message_ids = vec![following.message_id];
        assert!(matches!(
            admit(&other_handle, &following, AdmissionTicket::new()).await,
            crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
        ));
        x
    });
    let fault = Watch::new(
        &path,
        Plan {
            fail: if native {
                Vec::new()
            } else {
                vec![Step::ParentSync]
            },
            ..Default::default()
        },
    );
    if let Some(ticket) = refused.as_ref() {
        fault.fail_once(Step::ParentSync);
        rig.runtime.block_on(async {
            let plan = native_prepare::BootInputs::prepare_off_worker(runtime_root, 2)
                .await
                .unwrap();
            plan.restore(&shared).await.unwrap();
            assert!(!shared.turn_finalizer.native_boot_ready(channel).await);
        });
        assert_eq!(fault.count(Step::ParentSync), 1);
        assert_ne!(
            history
                .native_settlement(&namespace, ticket)
                .unwrap()
                .extra
                .get("not_sent")
                .and_then(Value::as_bool),
            Some(true)
        );
    }

    rig.mailbox = {
        let _entered = rig.runtime.enter();
        shared.mailbox(channel)
    };
    let (drive, fronts) = rig.drive();
    let _main_hook = BootWakeHook::install(channel, move || {
        crate::services::discord::queue_io::input_owner::drive::wake(drive.clone())
    });
    let (progress, other_progress) = std::sync::mpsc::channel();
    let _other_hook = BootWakeHook::install(other, move || progress.send(()).unwrap());
    rig.runtime.block_on(async {
        crate::services::discord::runtime_bootstrap::restore_queued_and_inflight_for_tests(
            &http, &shared, &provider,
        )
        .await;
        crate::services::discord::runtime_bootstrap::complete_active_reconcile(&shared).await;
    });
    other_progress
        .recv_timeout(WAIT_CAP)
        .expect("the unrelated channel must wake during the fault");
    if !native {
        let deadline = std::time::Instant::now() + WAIT_CAP;
        while fault.count(Step::ParentSync) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the real adoption barrier was not reached"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(fault.count(Step::ParentSync) >= 1);
        assert!(fault.flushed(Step::ParentSync).is_empty());
        assert_eq!(
            rig.runtime
                .block_on(rig.mailbox.v2_read(|owner| Ok(owner.is_some()))),
            Ok(false)
        );
        assert!(fronts.try_recv().is_err());
        assert!(rig.events().is_empty());
        assert_eq!(wake::owner_wakes(channel), 0);
    }
    drop(fault);

    let (front, settled) = fronts
        .recv_timeout(WAIT_CAP)
        .expect("boot retry must wake A");
    assert_eq!(front.1.message_id, rig.original.message_id);
    if let Some(ticket) = refused {
        assert_eq!(
            history
                .native_settlement(&namespace, &ticket)
                .unwrap()
                .extra["not_sent"],
            true
        );
        assert!(
            rig.runtime
                .block_on(shared.turn_finalizer.native_boot_ready(channel))
        );
    }
    assert_eq!(
        crate::services::platform::tmux::pane_liveness(&rig.name),
        crate::services::platform::tmux::PaneLiveness::Live
    );
    let claim = rig.claim(&front).expect("A's exact grant");
    let owner = rig.registration(
        &provider,
        target::Phase::Idle,
        &rig.transcript(),
        Execution::LocalTui,
    );
    assert_eq!(
        rig.with_turn(&provider, Some(&rig.name), |turn, sender| {
            execute_front(turn, sender, claim, owner, settled)
        }),
        Ok(())
    );
    assert_eq!(rig.events(), ["paste", "Enter"]);
    assert_eq!(wake::owner_wakes(channel), 1);
    assert!(fronts.try_recv().is_err());
    server.abort();
}

struct BootWakeHook(poise::serenity_prelude::ChannelId);

impl BootWakeHook {
    fn install(
        channel: poise::serenity_prelude::ChannelId,
        hook: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        use crate::services::discord::queue_io::cancel_backstop_test_support as wake;
        assert!(wake::set_owner_wake_for_tests(channel, Some(Arc::new(hook))).is_none());
        Self(channel)
    }
}

impl Drop for BootWakeHook {
    fn drop(&mut self) {
        crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests(
            self.0, None,
        );
    }
}

async fn boot_native_refusal(
    rig: &Rig,
    handle: &ChannelMailboxHandle,
    history: &crate::services::tui_input::human_frame::history::v2::Registry,
    namespace: &str,
) -> crate::services::tui_input::human_frame::history::v2::native::Ticket {
    use crate::services::tui_input::human_frame::history::v2::native::{Episode, Ticket};
    let mut item = rig.original.clone();
    item.message_id -= 1;
    item.source_message_ids = vec![item.message_id];
    item.text = "earlier no-key X".to_owned();
    handle
        .v2_admit_ticket(item.clone(), "boot-x".into())
        .await
        .unwrap();
    let mut attempt = rig
        .registration(
            &ProviderKind::Claude,
            target::Phase::Busy,
            &rig.transcript(),
            Execution::LocalTui,
        )
        .attempt;
    attempt["nonce"] = json!("boot-x-attempt");
    let input = handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            owner.reserve(
                serde_json::from_value(attempt).unwrap(),
                serde_json::from_value(
                    json!({"frame":"earlier no-key X","digest":"fixture","attribution":{}}),
                )
                .unwrap(),
            )?;
            Ok(owner.json()?["head_injection"].clone())
        })
        .await
        .unwrap();
    let key = json!({"identity":input["identity"],"attempt":input["attempt"]});
    history.prepare(namespace, &input).unwrap();
    let ticket = Ticket {
        key: key.clone(),
        channel_id: rig.channel,
        extra: Default::default(),
        source: Some(history.source(namespace, &key).unwrap()),
        owning_episode: Some(Episode {
            user_message_id: item.message_id,
            generation: 1,
            turn_nonce: "boot-x-episode".into(),
            extra: Default::default(),
        }),
    };
    history.prepare_native(namespace, &ticket).unwrap();
    let channel = rig.channel;
    handle
        .v2_request(move |slot| {
            let attempt = serde_json::from_value(key.clone()).unwrap();
            let (_, proof) = crate::services::claude_tui::owner_input::capture_scope(
                "claude".into(),
                json!({"host":"none","_attempt":key}),
                channel,
                Arc::new(|_| Ok(())),
                Arc::new(|_, _| Ok(())),
                Arc::new(|_| Ok(())),
                || crate::services::claude_tui::owner_input::vetoed("readiness unproven"),
            );
            slot.as_mut()
                .unwrap()
                .refuse_not_sent(&attempt, proof.unwrap())
        })
        .await
        .unwrap();
    ticket
}
