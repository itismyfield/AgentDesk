use super::*;
use crate::services::discord::recovery_engine::herdr_reader::{
    ATTACHES, ReconnectCounts, reconnect_counts, reconnect_restarted_herdr_with_shared,
};
use crate::services::session_host;

#[path = "root_replaced_recovery_tests.rs"]
mod root_replaced_recovery_tests;

fn restart_hosts(fx: &Fixture, channel: u64) -> crate::config::Config {
    serde_json::from_value(json!({
        "server": {}, "cluster": {"instance_id": NODE},
        "agents": [{"id":"strategy", "name":"Strategy", "channels": {
            "claude": {"id": channel.to_string(), "runtime":"tui"}}}],
        "session_hosts": {"herdr": {
            "endpoints": {(KEY): {"mode": "user_default", "execution_node": NODE, "socket_path": fx.rig.socket(),
                "herdr_home":"/adk/herdr", "herdr_session": SESSION}},
            "channels": {(channel.to_string()): KEY}}}
    }))
    .unwrap()
}

fn restart_thread_hosts(
    fx: &Fixture,
    parent: u64,
) -> (crate::config::Config, poise::serenity_prelude::GuildChannel) {
    let config = restart_hosts(fx, parent);
    let thread = serde_json::from_value(json!({
        "id": CHANNEL.to_string(), "parent_id": parent.to_string(),
        "type": 11, "name": "returning thread",
    }))
    .unwrap();
    (config, thread)
}

pub(super) fn launch(fx: &Fixture, launcher: &Arc<Launcher>) -> (String, Started) {
    launch_with(fx, launcher, || {
        let started = fx.start_provider(launcher, true)?;
        fx.answer(&started);
        Some(started)
    })
}

pub(super) fn launch_pinless(fx: &Fixture, launcher: &Arc<Launcher>) -> (String, Started) {
    launch_with(fx, launcher, || {
        let started = fx.start_provider(launcher, false)?;
        crate::services::claude_tui::readiness::test_support::pre_source(
            fx.logical(),
            &started.path,
        );
        fx.started.store(true, Ordering::SeqCst);
        let (status, _) = fx.ingress.send_envelope(
            &format!("/hooks/claude/SessionStart?session_id={}", started.session),
            &json!({"session_id": started.session, "source": "startup",
                "transcript_path": started.path}),
            None,
            Some(&started.envelope),
        );
        assert_eq!(status, 202);
        fx.answer_with_submit_before_transcript(&started);
        Some(started)
    })
}

pub(super) fn launch_with(
    fx: &Fixture,
    launcher: &Arc<Launcher>,
    play: impl FnOnce() -> Option<Started>,
) -> (String, Started) {
    let started = Mutex::new(None);
    let (result, _) = fx.turn(&HostedRecord::Legacy, &fx.ports(launcher), || {
        *started.lock().unwrap() = play();
    });
    assert_eq!(result, Ok(()));
    assert_eq!(fx.row(), Some(HostedState::Bound));
    let nonce = launcher.nonces.lock().unwrap()[0].clone();
    (nonce, started.into_inner().unwrap().unwrap())
}

fn forget_launched_process(fx: &Fixture, nonce: &str) {
    use crate::services::tui_prompt_dedupe as dedupe;
    let logical = fx.logical();
    assert!(dedupe::herdr_execution_listed(logical));
    assert_eq!(
        dedupe::herdr_listed_execution(logical).as_deref(),
        Some(nonce)
    );
    dedupe::release_herdr_execution(logical, nonce);
    assert!(!dedupe::herdr_execution_listed(logical));
    dedupe::reset_state_for_tests();
    dedupe::binding_events::forget_channel_for_tests(CHANNEL);
}

fn restarted_runtime(fx: &Fixture) -> Arc<crate::services::discord::SharedData> {
    runtime_on(&fx.pool)
}

fn runtime_on(pool: &PgPool) -> Arc<crate::services::discord::SharedData> {
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let runtime = Arc::get_mut(&mut shared).unwrap();
    runtime.token_hash = TOKEN.into();
    runtime.restart.current_generation = 1;
    shared
}

fn restart_and_reconnect(fx: &Fixture, nonce: &str, queue_first: bool) -> ReconnectCounts {
    use crate::services::discord::ChannelId;
    use crate::services::discord::queue_io::input_owner::{admission::Admission, ingress};
    use crate::services::discord::recovery_engine::herdr_reader::first_input_waits;
    use crate::services::discord::router::message_handler::OwnerTurn;
    use crate::services::discord::session_transition::SessionTransitionLease;
    use crate::services::turn_orchestrator::{Intervention, InterventionMode};
    use poise::serenity_prelude::{MessageId, UserId};
    let mut shared = restarted_runtime(fx);
    Arc::get_mut(&mut shared).unwrap().router_ports.owner_wake = |_, _| {};
    forget_launched_process(fx, nonce);
    let _runtime = fx.rt.enter();
    let _registry = fx.rig.registry_on_this_thread();
    let _hosts = crate::config::session_hosts::force_config_for_test(&restart_hosts(fx, CHANNEL));
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(CHANNEL);
    fx.rig.show_panes(&[PANE]);
    let queue = || async {
        let intervention = |id, text: &str| Intervention {
            author_id: UserId::new(1),
            author_is_bot: false,
            message_id: MessageId::new(id),
            queued_generation: shared.restart.current_generation,
            source_message_ids: Vec::new(),
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: text.into(),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        };
        let handle = shared.mailbox(channel);
        handle
            .v2_ensure_channel(&shared.queue_persistence_context(&provider), channel)
            .await
            .unwrap();
        for item in [intervention(101, "질문"), intervention(102, "next")] {
            let original = ingress::original(&provider, channel, None, &item).unwrap();
            assert!(matches!(
                original.admit(&handle).await,
                Admission::Accepted(_)
            ));
        }
    };
    if queue_first {
        fx.rt.block_on(queue());
        let transition = SessionTransitionLease::try_acquire(shared.as_ref(), channel).unwrap();
        assert!(
            fx.rt
                .block_on(first_input_waits(&shared, &provider, channel))
        );
        let ids = fx
            .rt
            .block_on(shared.mailbox(channel).v2_request(|slot| {
                Ok(slot
                    .as_ref()
                    .unwrap()
                    .snapshot
                    .items
                    .iter()
                    .map(|item| item.message_id)
                    .collect::<Vec<_>>())
            }))
            .unwrap();
        assert_eq!(ids, [101, 102]);
        fx.rt.block_on(tokio::task::yield_now());
        assert_eq!(
            fx.rig.sends().len(),
            2,
            "first input held while its transition is unavailable"
        );
        drop(transition);
    }
    reconnect_restarted_herdr_with_shared(&shared, &provider);
    let published = reconnect_counts();
    assert_eq!(
        (published.channels, published.published, published.withheld),
        (1, 1, 0)
    );
    let attempts = ATTACHES.get();
    let reads = crate::services::discord::herdr_terminate::root_replaced::CURRENT_READS.get();
    let transition = SessionTransitionLease::try_acquire(shared.as_ref(), channel).unwrap();
    reconnect_restarted_herdr_with_shared(&shared, &provider);
    assert_eq!(reconnect_counts(), published);
    assert_eq!(ATTACHES.get(), attempts);
    assert_eq!(
        crate::services::discord::herdr_terminate::root_replaced::CURRENT_READS.get(),
        reads
    );
    drop(transition);
    if !queue_first {
        fx.rt.block_on(queue());
    }
    assert!(
        !fx.rt
            .block_on(first_input_waits(&shared, &provider, channel))
    );
    let (owner, settled) = fx
        .rt
        .block_on(OwnerTurn::claimed_for_test(&shared, channel));
    assert_eq!(
        (owner.front().1.message_id, owner.front().1.text.as_str()),
        (101, "질문")
    );
    fx.rt.block_on(owner.complete_locally());
    assert_eq!(fx.rt.block_on(settled).unwrap(), Ok(()));
    let ids = fx
        .rt
        .block_on(shared.mailbox(channel).v2_request(|slot| {
            Ok(slot
                .as_ref()
                .unwrap()
                .snapshot
                .items
                .iter()
                .map(|item| item.message_id)
                .collect::<Vec<_>>())
        }))
        .unwrap();
    assert_eq!(ids, [102]);
    reconnect_counts()
}

#[test]
fn a_first_input_outwaits_another_holder_of_its_channel_transition_pg() {
    use crate::services::discord::ChannelId;
    use crate::services::discord::recovery_engine::herdr_reader::first_input_waits;
    let fx = Fixture::new("transition-held", None);
    let (nonce, _) = launch(&fx, &Arc::new(Launcher::default()));
    forget_launched_process(&fx, &nonce);
    fx.rig.show_panes(&[PANE]);
    let shared = restarted_runtime(&fx);
    let _hosts = crate::config::session_hosts::force_config_for_test(&restart_hosts(&fx, CHANNEL));
    let _registry = fx.rig.registry_on_this_thread();
    let _runtime = fx.rt.enter();
    let (provider, channel) = (ProviderKind::Claude, ChannelId::new(CHANNEL));
    reconnect_restarted_herdr_with_shared(&shared, &provider);
    fx.rt.block_on(async {
        let locks = &shared.session_transition_locks;
        let held = locks.acquire(channel).await.unwrap();
        let mut waits = std::pin::pin!(first_input_waits(&shared, &provider, channel));
        let early = tokio::time::timeout(Duration::from_millis(500), waits.as_mut()).await;
        assert!(early.is_err(), "judged under another holder: {early:?}");
        drop(held);
        assert!(!waits.await);
    });
}

#[test]
fn a_live_row_outside_the_restart_route_is_refused_once_pg() {
    let fx = Fixture::new("refused-route-once", None);
    let (nonce, _) = launch(&fx, &Arc::new(Launcher::default()));
    forget_launched_process(&fx, &nonce);
    fx.rig.show_panes(&[PANE]);
    let shared = restarted_runtime(&fx);
    let mut config = restart_hosts(&fx, CHANNEL);
    config.session_hosts.herdr.channels.clear();
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let _registry = fx.rig.registry_on_this_thread();
    let _runtime = fx.rt.enter();
    let before = ATTACHES.get();
    reconnect_restarted_herdr_with_shared(&shared, &ProviderKind::Claude);
    let refused = reconnect_counts();
    assert_eq!((refused.channels, refused.withheld), (1, 1));
    assert_eq!(ATTACHES.get(), before + 1);
    reconnect_restarted_herdr_with_shared(&shared, &ProviderKind::Claude);
    assert_eq!(reconnect_counts(), refused);
    assert_eq!(ATTACHES.get(), before + 1);
    assert_eq!(fx.row(), Some(HostedState::Bound));
    assert!(crate::services::tui_prompt_dedupe::herdr_listing(fx.logical()).is_none());
}

#[test]
fn a_late_checked_thread_parent_retries_and_wakes_the_waiting_owner_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::ChannelId;
    use crate::services::discord::queue_io::{
        cancel_backstop_test_support as wakes,
        input_admission::{Admission, AdmissionTicket, admit},
    };
    use crate::services::discord::recovery_engine::herdr_reader::first_input_waits;
    use crate::services::session_host::thread_host::{self, Execution, PolicyHost};
    use crate::services::tui_o::cutover::{
        record_discord_channel_read, record_thread_child, test_override::force_channels,
    };
    use crate::services::tui_prompt_dedupe::herdr_listing;
    use crate::services::turn_orchestrator::queued_head::v2_types::InputLocation;

    for unresolved in [false, true] {
        let tag = if unresolved {
            "parent-unreadable"
        } else {
            "parent-not-yet-read"
        };
        let fx = Fixture::new(tag, None);
        let (nonce, _) = launch(&fx, &Arc::new(Launcher::default()));
        forget_launched_process(&fx, &nonce);
        fx.rig.show_panes(&[PANE]);
        let parent = CHANNEL - 1;
        let (config, thread) = restart_thread_hosts(&fx, parent);
        let _hosts = crate::config::session_hosts::force_config_for_test(&config);
        let _boot = force_channels(&[(parent, ClaudeTui)]);
        let _registry = fx.rig.registry_on_this_thread();
        let _runtime = fx.rt.enter();
        if unresolved {
            assert!(
                record_discord_channel_read(CHANNEL, Err("parent read failed".into())).is_err()
            );
            assert!(matches!(
                thread_host::parent_policy(CHANNEL),
                PolicyHost::Unknown(_)
            ));
        }
        let channel = ChannelId::new(CHANNEL);
        let mut shared = restarted_runtime(&fx);
        Arc::get_mut(&mut shared).unwrap().router_ports.owner_wake = |_, channel| {
            assert!(
                thread_host::current_execution_cached(channel.get())
                    .endpoint()
                    .is_some()
            );
            wakes::record_owner_wake(channel);
        };
        let provider = ProviderKind::Claude;
        let input = 8_280_301u64;
        let mailbox = shared.mailbox(channel);
        fx.rt.block_on(async {
            let persistence =
                crate::services::discord::queue_persistence_context(&shared, &provider, channel);
            mailbox
                .v2_ensure_channel(&persistence, channel)
                .await
                .unwrap();
            let original = serde_json::from_value(json!({
                "author_id": 7, "channel_id": CHANNEL, "message_id": input,
                "source_message_ids": [input], "queued_generation": 1, "text": "waiting for thread"
            }))
            .unwrap();
            let ticket = AdmissionTicket::new();
            assert_eq!(
                admit(&mailbox, &original, ticket.clone()).await,
                Admission::Accepted(ticket)
            );
        });
        use crate::services::discord::pg_wakeup::{Topic, subscribe};
        let mut wake = subscribe(&fx.pool, Topic::PresenceUnbound);
        fx.rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(5), wake.changed())
                .await
                .unwrap();
        });
        let woke = wakes::owner_wakes(channel);
        reconnect_restarted_herdr_with_shared(&shared, &provider);
        let pending = reconnect_counts();
        assert_eq!(
            (
                pending.channels,
                pending.published,
                pending.unknown,
                pending.withheld
            ),
            (1, 0, usize::from(unresolved), usize::from(!unresolved))
        );
        assert_eq!(herdr_listing(fx.logical()), None);
        assert_eq!(wakes::owner_wakes(channel), woke);
        if unresolved {
            assert!(
                fx.rt
                    .block_on(first_input_waits(&shared, &provider, channel))
            );
        }

        assert!(record_thread_child(&thread, false));
        thread_host::record_judged(
            CHANNEL,
            &crate::services::provider::ProviderKind::Claude,
            None,
        );
        assert_eq!(
            thread_host::current_execution_cached(CHANNEL),
            Execution::Unknown
        );
        reconnect_restarted_herdr_with_shared(&shared, &provider);
        assert_eq!(reconnect_counts().published, 1);
        assert_eq!(
            thread_host::current_execution_cached(CHANNEL),
            Execution::Hosted(crate::config::session_hosts::herdr_endpoint(parent).unwrap())
        );
        assert_eq!(herdr_listing(fx.logical()), Some((nonce, true)));
        assert_eq!(wakes::owner_wakes(channel), woke + 1);
        assert!(matches!(
            fx.rt.block_on(mailbox.v2_input_location(input)),
            Ok(InputLocation::Queued | InputLocation::Held)
        ));
        reconnect_restarted_herdr_with_shared(&shared, &provider);
        assert_eq!(wakes::owner_wakes(channel), woke + 1);
        fx.rt.block_on(crate::services::turn_host::for_turn(
            None,
            &provider,
            CHANNEL,
            Some(&session_key(&fx.owner)),
        ));
        assert_eq!(
            thread_host::current_execution_cached(CHANNEL).endpoint(),
            None
        );
        reconnect_restarted_herdr_with_shared(&shared, &provider);
        assert!(
            thread_host::current_execution_cached(CHANNEL)
                .endpoint()
                .is_some()
        );
        assert_eq!(wakes::owner_wakes(channel), woke + 2);
        assert!(matches!(
            fx.rt.block_on(mailbox.v2_input_location(input)),
            Ok(InputLocation::Queued | InputLocation::Held)
        ));
        thread_host::record_judged(CHANNEL, &provider, None);
        assert_eq!(fx.rig.sends(), prompt_sends());
    }
}

#[test]
fn transient_provider_and_marker_reads_hold_input_until_restart_retry_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, load_hosted_execution_pg,
    };
    use crate::services::discord::ChannelId;
    use crate::services::discord::herdr_terminate::root_replaced::{self, Recovery};
    use crate::services::discord::recovery_engine::herdr_reader::first_input_waits;
    use crate::services::session_host::herdr_socket_rig_tests::PROVIDER;
    use crate::services::tui_prompt_dedupe::{admitted_herdr_source_at, herdr_listing};

    for marker_lost in [false, true] {
        let fx = Fixture::new(
            if marker_lost {
                "marker-lost"
            } else {
                "provider-unverified"
            },
            None,
        );
        let (nonce, _) = launch(&fx, &Arc::new(Launcher::default()));
        forget_launched_process(&fx, &nonce);
        let shared = restarted_runtime(&fx);
        shared.restart.reconcile_done.store(true, Ordering::Release);
        let config = restart_hosts(&fx, CHANNEL);
        let _hosts = crate::config::session_hosts::force_config_for_test(&config);
        let _registry = fx.rig.registry_on_this_thread();
        let _runtime = fx.rt.enter();
        let runtime = first_input_runtime(&fx, config);
        let marker = session_host::session_temp_path(fx.logical(), "host_kind");
        fx.rig.show_panes(&[PANE]);
        if marker_lost {
            std::fs::remove_file(&marker).unwrap();
        } else {
            fx.rig.foreground(&[PROVIDER + 100]);
            let HostedRecord::Known(record) = fx.record() else {
                panic!("Bound fixture");
            };
            let reading = herdr_endpoints().view(&record).unwrap().read_execution();
            assert!(matches!(
                reading,
                PaneReading::Present {
                    provider: PaneProvider::Unverified(_),
                    ..
                }
            ));
        }

        let provider = ProviderKind::Claude;
        let channel = ChannelId::new(CHANNEL);
        reconnect_restarted_herdr_with_shared(&shared, &provider);
        let pending = reconnect_counts();
        assert_eq!(
            (pending.channels, pending.unknown, pending.withheld),
            (1, 1, 0)
        );
        assert!(runtime.block_on(first_input_waits(&shared, &provider, channel)));
        assert_eq!(fx.row(), Some(HostedState::Bound));
        assert_eq!(herdr_listing(fx.logical()), Some((nonce.clone(), false)));
        if marker_lost {
            let HostedLookup::Found(row) = fx.rt.block_on(load_hosted_execution_pg(
                &fx.pool,
                HostedLookupKey::SessionKey(&session_key(&fx.owner)),
            )) else {
                panic!("Bound fixture");
            };
            assert!(matches!(
                root_replaced::result_for_test(&row),
                Some(Recovery::Held(_))
            ));
            std::fs::write(marker, "herdr").unwrap();
        } else {
            fx.rig.foreground(&[PROVIDER]);
        }

        reconnect_restarted_herdr_with_shared(&shared, &provider);
        let ready = reconnect_counts();
        assert_eq!((ready.channels, ready.published, ready.unknown), (1, 1, 0));
        assert!(admitted_herdr_source_at(CHANNEL, fx.logical(), &nonce));
        assert!(!runtime.block_on(first_input_waits(&shared, &provider, channel)));
        assert_eq!(fx.rig.sends(), prompt_sends());
    }
}

#[test]
fn a_stale_restart_row_cannot_leave_its_nonce_admitted_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::recovery_engine::herdr_attach::HerdrSourceAttach;
    use crate::services::discord::tui_prompt_relay::herdr_source::attach_restarted_herdr_source;
    use crate::services::session_host::thread_host::{self, Execution};
    use crate::services::tui_o::cutover::{record_thread_child, test_override::force_channels};
    use crate::services::tui_prompt_dedupe::{
        admitted_herdr_source_at, herdr_listing, runtime_binding_for_tmux_session,
    };

    let fx = Fixture::new("stale-restart-admission", None);
    let (nonce, _) = launch(&fx, &Arc::new(Launcher::default()));
    forget_launched_process(&fx, &nonce);
    fx.rig.show_panes(&[PANE]);
    let mut shared = restarted_runtime(&fx);
    Arc::get_mut(&mut shared)
        .unwrap()
        .router_ports
        .attach_restarted_herdr_source = |pool, row, channel, reader| {
        Box::pin(async move {
            let attached = attach_restarted_herdr_source(pool, row, channel, reader).await;
            assert!(matches!(
                attached,
                HerdrSourceAttach::Published { bound: true, .. }
            ));
            let HostedRecord::Known(record) = &row.record else {
                panic!("expected the launched execution");
            };
            assert_eq!(
                herdr_listing(&record.owner.logical_key),
                Some((record.execution_nonce.clone(), true))
            );
            assert!(runtime_binding_for_tmux_session(&record.owner.logical_key).is_some());
            assert_eq!(
                thread_host::current_execution_cached(channel),
                Execution::Unknown
            );
            sqlx::query("UPDATE sessions SET hosted_execution = NULL WHERE id = $1")
                .bind(row.session_id())
                .execute(pool)
                .await
                .unwrap();
            attached
        })
    };
    let parent = CHANNEL - 2;
    let (config, thread) = restart_thread_hosts(&fx, parent);
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let _boot = force_channels(&[(parent, ClaudeTui)]);
    assert!(record_thread_child(&thread, false));
    thread_host::record_judged(
        CHANNEL,
        &crate::services::provider::ProviderKind::Claude,
        None,
    );
    let _registry = fx.rig.registry_on_this_thread();
    let _runtime = fx.rt.enter();
    reconnect_restarted_herdr_with_shared(&shared, &ProviderKind::Claude);
    assert_eq!(reconnect_counts().withheld, 1);
    assert!(!admitted_herdr_source_at(CHANNEL, fx.logical(), &nonce));
    assert_eq!(herdr_listing(fx.logical()), Some((nonce, false)));
    assert_eq!(
        thread_host::current_execution_cached(CHANNEL),
        Execution::Unknown
    );
    assert!(runtime_binding_for_tmux_session(fx.logical()).is_none());
}

fn second_turn(fx: &Fixture, launcher: &Arc<Launcher>, started: &Started) -> Result<(), String> {
    let row = fx.record();
    let (result, _) = fx.turn(&row, &fx.ports(launcher), || {
        if wait_for(&fx.finished, "the prompt", || fx.rig.sends().len() == 4) {
            let session = &started.session;
            let user = json!({"type": "user", "sessionId": session, "timestamp": chrono::Utc::now().to_rfc3339(),
                "message": {"role": "user", "content": "질문"}});
            let answer = json!({"type": "assistant", "sessionId": session, "message": {
                "role": "assistant", "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "답"}]}});
            let done = json!({"type": "system", "subtype": "turn_duration", "sessionId": session});
            append(&started.path, &[user, answer, done]);
        }
    });
    result
}

#[test]
fn missing_o_cursor_starts_fresh_and_delivers_two_turns_without_reposting_pg() {
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::shadow::ShadowProvider::Claude;
    use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
    use crate::services::tui_o::writer::binding::{BindingEvents, ChannelBindingLog};
    use crate::services::tui_o::writer::deliver::{ChannelWriter, Step};
    use crate::services::tui_o::writer::host::test_io::{Alarms, AnyLease, Posts};
    use crate::services::tui_o::writer::{pieces::UnitDeriver, rotation::Sources};

    let fx = Fixture::new("no-cursor", None);
    let (old, path) = fx.seed_resumable(false);
    let log = Arc::new(ChannelBindingLog::new(CHANNEL, Claude));
    let previous = log.binding_events_since(CHANNEL, 0).unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, fx._root.path())
        .unwrap()
        .unwrap();
    let at = chrono::Utc::now();
    let era = store
        .begin_fixture_era(&[CHANNEL], at, |channel| {
            Ok(Initialized {
                channel,
                sources: Vec::new(),
                initial_binding_seq: Some(previous.last().unwrap().seq),
                initial_anchor: 100,
                build_digest: "fixture".into(),
                policy_parent: None,
                at,
            })
        })
        .unwrap();
    let channel = store.open_channel(&era, CHANNEL).unwrap().unwrap();
    let posts = Arc::new(Posts::default());
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let mut writer = ChannelWriter::new(channel, gate, posts.clone(), AnyLease, Alarms::default());
    let mut sources = Sources::new(CHANNEL, Claude, log);
    let mut deriver = UnitDeriver::new(CHANNEL, Claude);
    let mut owed = std::collections::VecDeque::new();
    sources
        .resume(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    let mut delivered = || {
        fx.rt.block_on(async {
            sources.follow(&mut writer).unwrap();
            sources
                .capture(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            while let Some(item) = owed.pop_front() {
                assert_eq!(writer.deliver(&item).await, Step::Done);
            }
            posts.to(CHANNEL)
        })
    };

    let launcher = Arc::new(Launcher::default());
    let (_, started) = launch(&fx, &launcher);
    assert_ne!(started.session, old);
    assert_ne!(started.path, path);
    assert!(!fx.launch_script().contains("'--resume'"));
    assert_eq!(fx.rig.sends(), prompt_sends());
    assert_eq!(delivered(), ["답"]);

    let (second, _) = fx.turn(&fx.record(), &fx.ports(&launcher), || {
        fx.answer_after(&started, 2);
    });
    assert_eq!(second, Ok(()));
    assert_eq!(fx.rig.sends(), [prompt_sends(), prompt_sends()].concat());
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    assert_eq!(delivered(), ["답", "답"]);
    assert_eq!(
        crate::services::claude::fresh_notice::posted_for_tests(&old),
        1
    );
}

#[test]
fn t_r1_a_restart_reconnects_a_matched_bound_pane_and_its_next_turn_prompts_once_pg() {
    for queue_first in [true, false] {
        let fx = Fixture::new(
            if queue_first {
                "queue-first"
            } else {
                "attach-first"
            },
            None,
        );
        let launcher = Arc::new(Launcher::default());
        let (nonce, started) = launch(&fx, &launcher);
        let counts = restart_and_reconnect(&fx, &nonce, queue_first);
        let reconnected = ReconnectCounts {
            channels: 1,
            published: 1,
            ..ReconnectCounts::default()
        };
        assert_eq!(counts, reconnected);
        let binding =
            crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical());
        assert_eq!(
            binding.and_then(|binding| binding.session_id),
            Some(started.session.clone())
        );
        assert_eq!(second_turn(&fx, &launcher, &started), Ok(()));
        let sends = fx.rig.sends();
        assert_eq!(sends.len(), 4, "{sends:?}");
        assert_eq!(sends[2..], prompt_sends()[..]);
        assert_eq!(
            launcher.creates.load(Ordering::SeqCst),
            1,
            "nothing relaunched"
        );
    }
}

#[test]
fn a_restart_reconnects_a_running_core_session_and_retires_an_ended_one_pg() {
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    use crate::services::tui_prompt_dedupe::admitted_herdr_source_at;
    for kind in [HostKind::HerdrCore, HostKind::Rex] {
        let (fx, core) = (Fixture::new(kind.as_str(), None), FakeCore::start(kind));
        let (nonce, _) = launch(&fx, &Arc::new(Launcher::default()));
        let HostedRecord::Known(mut record) = fx.record() else {
            panic!("the launch left no execution");
        };
        let moved = core.take_over_stored(&fx.pool, &mut record, &[]);
        let _hosts = fx.rt.block_on(moved);
        let _runtime = fx.rt.enter();
        let _registry = fx.rig.registry_on_this_thread();
        let restart = || {
            forget_launched_process(&fx, &nonce);
            reconnect_restarted_herdr_with_shared(&restarted_runtime(&fx), &ProviderKind::Claude);
            admitted_herdr_source_at(CHANNEL, fx.logical(), &nonce)
        };
        assert!(restart(), "{kind:?}: {:?}", reconnect_counts());
        assert_eq!(fx.row(), Some(HostedState::Bound), "{kind:?}");
        core.world().sessions[0].live = false;
        assert!(!restart(), "{kind:?}: {:?}", reconnect_counts());
        assert_eq!(fx.row(), Some(HostedState::Retired), "{kind:?}");
        assert_eq!(fx.rig.sends(), prompt_sends(), "{kind:?}");
    }
}

#[test]
fn reconnect_pass_is_shared_across_threads_and_isolated_between_fixtures_pg() {
    use crate::services::discord::recovery_engine::herdr_reader::{
        ReconnectFixture, local_reconnect_health,
    };
    use crate::services::tui_prompt_dedupe::release_herdr_execution;

    let fx = Fixture::new("reconnect-shared", None);
    let launcher = Arc::new(Launcher::default());
    let (nonce, started) = launch(&fx, &launcher);
    let first = ReconnectFixture::default();
    let other = ReconnectFixture::default();
    let published = ReconnectCounts {
        channels: 1,
        published: 1,
        ..ReconnectCounts::default()
    };
    let restart = || {
        forget_launched_process(&fx, &nonce);
        let _runtime = fx.rt.enter();
        let _registry = fx.rig.registry_on_this_thread();
        let _hosts =
            crate::config::session_hosts::force_config_for_test(&restart_hosts(&fx, CHANNEL));
        fx.rig.show_panes(&[PANE]);
        reconnect_restarted_herdr_with_shared(&restarted_runtime(&fx), &ProviderKind::Claude);
        reconnect_counts()
    };
    assert_eq!(first.scope(restart), published);
    let install_registry = fx.rig.thread_installer(NODE, KEY, SESSION);
    let read = std::thread::spawn(move || {
        assert_eq!(first.scope(reconnect_counts), published);
        assert_eq!(other.scope(reconnect_counts), ReconnectCounts::default());
        assert_eq!(first.scope(local_reconnect_health), None);
        install_registry();
        let (counts, holds) = first.scope(local_reconnect_health).unwrap();
        assert_eq!(counts, published);
        assert!(holds.is_some());
        assert_eq!(
            other.scope(local_reconnect_health),
            Some((ReconnectCounts::default(), None))
        );
        (first, other)
    });
    let (first, other) = crate::test_support::wait::join_within(read, LIMIT);

    fx.rig.restart_shell(&context_of(&nonce));
    let withheld = ReconnectCounts {
        channels: 1,
        withheld: 1,
        ..ReconnectCounts::default()
    };
    assert_eq!(other.scope(restart), withheld);
    assert_eq!(first.scope(reconnect_counts), published);
    assert!(
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical())
            .is_none()
    );
    assert!(second_turn(&fx, &launcher, &started).is_err());
    assert_eq!(fx.rig.sends().len(), 2);
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    release_herdr_execution(fx.logical(), &nonce);
}

#[test]
fn the_running_relay_reconnects_a_pane_its_first_pass_could_not_read_pg() {
    use crate::services::discord::tui_prompt_relay::spawn_claude_idle_transcript_relay;
    use crate::services::tui_prompt_dedupe as dedupe;

    let fx = Fixture::new("relay-reconnect", None);
    let (nonce, _) = launch(&fx, &Arc::new(Launcher::default()));
    forget_launched_process(&fx, &nonce);
    fx.rig.answer("session.snapshot", json!({"type": "ok"}));
    let snapshots = || {
        let requests = fx.rig.requests();
        let reads = requests
            .iter()
            .filter(|request| request["method"] == "session.snapshot");
        reads.count()
    };
    let before = snapshots();
    let shared = restarted_runtime(&fx);
    let runtime = first_input_runtime(&fx, restart_hosts(&fx, CHANNEL));
    runtime.block_on(async { spawn_claude_idle_transcript_relay(shared) });
    let ended = AtomicBool::new(false);
    assert!(wait_for(&ended, "the first pass", || snapshots() > before));
    assert!(dedupe::runtime_binding_for_tmux_session(fx.logical()).is_none());
    fx.rig.show_panes(&[PANE]);
    assert!(wait_for(&ended, "a later pass", || {
        dedupe::runtime_binding_for_tmux_session(fx.logical()).is_some()
    }));
    assert!(dedupe::herdr_execution_listed(fx.logical()));
}

pub(super) fn clear_pending(fx: &Fixture, cleared: &str) -> std::path::PathBuf {
    use crate::services::tui_prompt_dedupe::binding_events::{
        self, BindingCause, CauseSource, HookSignal, Proposal,
    };
    let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        fx.cwd.path(),
        cleared,
        None,
    )
    .unwrap();
    let text = path.display().to_string();
    let payload = json!({"source": "clear", "session_id": cleared, "transcript_path": text});
    let hook = HookSignal::from_payload_for_test("session_start", &payload);
    let proposal = Proposal {
        channel_id: CHANNEL,
        provider: "claude",
        tmux_session: fx.logical(),
        session_id: Some(cleared),
        path: &text,
        replaced: None,
        cause: CauseSource::Hook(BindingCause::Clear),
        hook: Some(&hook),
    };
    session_host::with_tmux_source_authority(fx.logical(), |_| {
        binding_events::record_pending(&proposal).unwrap();
    });
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(fx.logical()) else {
        panic!("the launched execution has a nonce");
    };
    let envelope = HookBindingEnvelope::capture_from_env("claude", |name| {
        (name == "AGENTDESK_BINDING_CONTEXT").then(|| context_of(&nonce).into_os_string())
    })
    .encode()
    .unwrap();
    let cleared_start = Started {
        session: cleared.into(),
        path: path.clone(),
        envelope,
    };
    let _registry = fx.rig.registry_on_this_thread();
    assert_eq!(cleared_start.hook(fx, "SessionStart", &payload), 202);
    path
}

fn first_input_runtime(fx: &Fixture, config: crate::config::Config) -> tokio::runtime::Runtime {
    use crate::services::tui_prompt_dedupe::binding_events;
    let install = fx.rig.thread_installer(NODE, KEY, SESSION);
    let root = binding_events::test_root();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .on_thread_start(move || {
            install();
            binding_events::set_test_root(root.as_deref());
            std::mem::forget(crate::config::session_hosts::force_config_for_test(&config));
        })
        .build()
        .unwrap()
}

#[test]
fn a_restarted_pending_clear_is_bound_only_for_its_admitted_nonce_pg() {
    use crate::services::discord::ChannelId;
    use crate::services::discord::recovery_engine::herdr_reader::first_input_waits;
    use crate::services::discord::turn_presence::activity::admitted_session;
    use crate::services::tui_prompt_dedupe as dedupe;

    let fx = Fixture::new("own-clear", None);
    let (nonce, _) = launch(&fx, &Arc::new(Launcher::default()));
    let _registry = fx.rig.registry_on_this_thread();
    let config = restart_hosts(&fx, CHANNEL);
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    assert!(!clear_pending(&fx, &uuid()).exists());
    forget_launched_process(&fx, &nonce);
    let shared = restarted_runtime(&fx);
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(CHANNEL);
    fx.rig.show_panes(&[PANE]);
    let runtime = first_input_runtime(&fx, config);
    assert!(!runtime.block_on(first_input_waits(&shared, &provider, channel)));
    let admitted = || {
        fx.rt
            .block_on(admitted_session(&shared, &provider, channel))
    };
    assert_eq!(admitted().as_deref(), Some(fx.logical()));
    let _entered = fx.rt.enter();
    reconnect_restarted_herdr_with_shared(&shared, &provider);
    let counts = reconnect_counts();
    assert_eq!((counts.published, counts.withheld), (1, 0));
    assert!(!dedupe::admitted_herdr_source_at(
        CHANNEL,
        fx.logical(),
        &nonce
    ));
    assert_eq!(admitted().as_deref(), Some(fx.logical()));
    dedupe::withhold_herdr_execution(fx.logical(), Some(&nonce));
    assert_eq!(admitted(), None);
}

fn bound_for_first_input(fx: &Fixture, nonce: &str) -> HostedExecution {
    let marker = session_host::session_temp_path(fx.logical(), "host_kind");
    std::fs::write(marker, "herdr").unwrap();
    let session = uuid();
    let transcript = fx.ingress.transcript(&session);
    append(
        &transcript,
        &[
            json!({"type":"user","sessionId":session,"message":{"role":"user","content":"previous turn"}}),
            json!({"type":"assistant","sessionId":session,"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"done"}]}}),
            json!({"type":"system","subtype":"turn_duration","sessionId":session}),
        ],
    );
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
        fx.logical(),
        claude(&transcript, &session),
    );
    crate::services::claude_tui::readiness::test_support::pre_source(fx.logical(), &transcript);
    HostedExecution {
        ownership: Default::default(),
        launch: None,
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: nonce.into(),
        location: Some(HostedLocation {
            host: "herdr".into(),
            execution_node: NODE.into(),
            endpoint_config_key: KEY.into(),
            socket_addr: fx.rig.socket().display().to_string(),
            named_session: SESSION.into(),
            pane_id: PANE.into(),
        }),
        expected: Some(expected(nonce)),
        source_ref: SourceRef {
            runtime_root: fx.owner.runtime_root.clone(),
            channel: fx.owner.channel_id.clone(),
            provider: "claude".into(),
            logical_key: fx.owner.logical_key.clone(),
            execution_nonce: nonce.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
        owner: fx.owner.clone(),
    }
}

#[test]
fn first_input_reaches_dead_bound_before_the_restart_pass_pg() {
    use crate::services::discord::recovery_engine::herdr_reader::first_input_waits;
    use crate::services::discord::{ChannelId, adk_session, host_defer_gate};
    use crate::services::session_host::herdr_socket_rig_tests::SHELL;
    use crate::services::tui_prompt_dedupe as dedupe;

    const NONCE: &str = "0123456789abcdef0123456789abcdef";
    for case in ["exited", "missing", "wrong-endpoint"] {
        let fx = Fixture::new(case, None);
        let shared = restarted_runtime(&fx);
        let channel = ChannelId::new(CHANNEL);
        let config = restart_hosts(&fx, CHANNEL);
        let _hosts = crate::config::session_hosts::force_config_for_test(&config);
        let _registry = fx.rig.registry_on_this_thread();
        let _switch = force_switch_for_test(Some(true));
        let _writer = crate::services::herdr_launch::force_writer_accepts(Some(true));
        let _owned = crate::services::tui_o::cutover::test_override::force_channels(&[(
            CHANNEL,
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        )]);
        let (store, era) =
            crate::services::herdr_launch::o_store_for_test(fx._root.path(), &[CHANNEL]);
        store
            .open_channel(&era, CHANNEL)
            .unwrap()
            .unwrap()
            .set_binding_checkpoint(1)
            .unwrap();
        let _admission = open_admission();
        let runtime = first_input_runtime(&fx, config);
        let mut record = bound_for_first_input(&fx, NONCE);
        fx.rig.run_provider(&fx.rig.context(NONCE), false);
        if case == "wrong-endpoint" {
            record.location.as_mut().unwrap().named_session = "foreign-session".into();
        }
        fx.store(&record);
        dedupe::withhold_herdr_execution(fx.logical(), Some(NONCE));
        runtime.block_on(async {
            let label = fx.logical().strip_prefix("AgentDesk-claude-").unwrap();
            host_defer_gate::tests::map_channel(&shared, channel, label).await;
            let key = adk_session::turn_session_key(&shared, channel, &shared.provider)
                .await
                .unwrap();
            sqlx::query("UPDATE sessions SET session_key=$1 WHERE channel_id=$2")
                .bind(key)
                .bind(CHANNEL.to_string())
                .execute(&fx.pool)
                .await
                .unwrap();
            let waiting = || first_input_waits(&shared, &shared.provider, channel);
            fx.rig.answer("session.snapshot", json!({"type":"ok"}));
            assert_eq!(waiting().await, case != "wrong-endpoint", "{case}");
            if case == "missing" {
                fx.rig.show_panes(&[]);
            } else {
                fx.rig.show_panes(&[PANE]);
                fx.rig.foreground(&[SHELL]);
            }
            assert!(!waiting().await, "{case}");
            let context = json!({"origin":"headless","source":"api"});
            super::super::OwnerTurn::recover_dead_for_test(&shared, channel, &context).await;
        });
        let state = if case == "wrong-endpoint" {
            HostedState::Bound
        } else {
            HostedState::Retired
        };
        assert_eq!(fx.row(), Some(state), "{case}");
        assert!(fx.rig.sends().is_empty());
    }
}

mod outside_claude {
    use std::process::{Child, Command, Stdio};

    use axum::http::Uri;

    use super::*;
    use crate::config::TestRuntimeRootGuard;
    use crate::config::session_hosts::{ForcedSessionHosts, force_config_for_test};
    use crate::db::dispatched_sessions::hosted_execution::derive::build_namespaced_session_key;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::claude_tui::transcript_tail::claude_transcript_path;
    use crate::services::discord::external_adopt::{AdoptRequest, Refusal, adopt, unbind_offline};
    use crate::services::discord::health::HealthRegistry;
    use crate::services::discord::recovery_engine::herdr_reader::first_input_waits;
    use crate::services::discord::runtime_bootstrap::owner_execution;
    use crate::services::discord::shared_state::test_rest;
    use crate::services::discord::{ChannelId, SharedData};
    use crate::services::herdr_launch::{force_writer_accepts, o_store_for_test};
    use crate::services::provider_cli::ProviderExecutionContext;
    use crate::services::session_host::hosted_run::HostedRun;
    use crate::services::session_host::registry::CoreExecution;
    use crate::services::session_host::registry::session_core_rig_tests::{FakeCore, boot_config};
    use crate::services::session_host::{HostKind, HostMutation, adopted};
    use crate::services::tui_o::channel_policy::BootChannels;
    use crate::services::tui_o::cutover::{self, test_override};
    use crate::services::tui_o::writer::binding::record_source;
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events};
    use crate::services::turn_host::{ExecutionMode, for_observation_in_mode};

    const PARENT: u64 = CHANNEL + 100;
    const THREAD: u64 = PARENT + 1;
    const SID: &str = "75830000-0000-4000-8000-000000000001";

    struct Rig {
        core: FakeCore,
        idle: FakeCore,
        claude: Child,
        handle: String,
        home: PathBuf,
        threads: Arc<AtomicUsize>,
        config: crate::config::Config,
        boot: Option<test_override::ChannelsGuard>,
        shared: Arc<SharedData>,
        _scope: (test_rest::Guard, ForcedSessionHosts, ForcedAdmission),
        pool: PgPool,
        db: Option<TestPostgresDb>,
        rt: tokio::runtime::Runtime,
        _root: TestRuntimeRootGuard,
    }

    fn run_claude(dir: &Path, managed: bool) -> Child {
        let (source, claude) = (dir.join("claude.sh"), dir.join("claude"));
        if !claude.exists() {
            std::fs::write(&source, "#!/bin/sh\nread held\n").unwrap();
            let copied = Command::new("cp").args([&source, &claude]).status();
            assert!(copied.unwrap().success());
            let executable = std::os::unix::fs::PermissionsExt::from_mode(0o700);
            std::fs::set_permissions(&claude, executable).unwrap();
        }
        let mut claude = Command::new(claude);
        claude
            .env_clear()
            .env("CLAUDE_CONFIG_DIR", dir.join("home"));
        if managed {
            claude.env("AGENTDESK_BINDING_CONTEXT", dir.join("context.json"));
        }
        let held = claude.current_dir(dir).stdin(Stdio::piped()).spawn();
        held.unwrap()
    }

    fn talks(home: &Path, claude: &Child, session: &str) {
        let record = json!({"pid": claude.id(), "sessionId": session,
            "startedAt": chrono::Utc::now().timestamp_millis()});
        let sessions = home.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let file = sessions.join(format!("{}.json", claude.id()));
        std::fs::write(file, record.to_string()).unwrap();
    }

    async fn discord(threads: Arc<AtomicUsize>) -> test_rest::Guard {
        let app = axum::Router::new().fallback(move |uri: Uri| {
            let named = uri.path().rsplit('/').next().unwrap_or_default().parse();
            let id =
                named.unwrap_or_else(|_| THREAD + threads.fetch_add(1, Ordering::SeqCst) as u64);
            let kind = if id == PARENT { 0 } else { 11 };
            let channel = json!({"id": id.to_string(), "guild_id": "1", "type": kind,
                "name": "ops", "parent_id": (id != PARENT).then(|| PARENT.to_string()),
                "position": 0, "permission_overwrites": [],
                "thread_metadata": (id != PARENT).then(|| json!({"archived": false,
                    "auto_archive_duration": 10080, "locked": false,
                    "archive_timestamp": "2026-12-26T00:00:00+00:00"}))});
            async move { axum::Json(channel) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = poise::serenity_prelude::HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        test_rest::install(Arc::new(http))
    }

    impl Rig {
        fn start(kind: HostKind) -> Self {
            let root = TestRuntimeRootGuard::new();
            let dir = root.path().canonicalize().unwrap();
            let (home, parent) = (dir.join("home"), PARENT.to_string());
            let core = FakeCore::start(kind);
            let idle = FakeCore::start(match kind {
                HostKind::Rex => HostKind::HerdrCore,
                _ => HostKind::Rex,
            });
            let at = (NODE, parent.as_str(), &ProviderKind::Claude);
            let mut config = boot_config(at, kind, &[&core, &idle]);
            config.cluster.enabled = true;
            config.cluster.gateway_preferred_instance_id = Some(NODE.into());
            config.tui_o =
                serde_json::from_value(json!({"writer": {"channels": [PARENT]}})).unwrap();
            let (hosts, logs) = (core.thread_installer(at, &[&idle]), dir.clone());
            binding_events::set_test_root(Some(&dir));
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .on_thread_start(move || {
                    hosts();
                    binding_events::set_test_root(Some(&logs));
                })
                .build()
                .unwrap();
            let threads = Arc::new(AtomicUsize::new(0));
            let (db, pool, rest) = rt.block_on(async {
                let db = TestPostgresDb::create().await;
                let pool = db.connect_and_migrate().await;
                (db, pool, discord(threads.clone()).await)
            });
            let claude = run_claude(&dir, false);
            talks(&home, &claude, SID);
            let transcript = claude_transcript_path(&dir, SID, Some(&home)).unwrap();
            let opened = json!({"type": "system", "subtype": "init", "sessionId": SID});
            append(&transcript, &[opened]);
            let handle = core.open_outside("mine");
            {
                let mut world = core.world();
                world.pid = Some(std::process::id());
                world.foreground = Some(claude.id());
                world.on_input = Some(Box::new(move |session| {
                    let prompt = session.typed.last().cloned().unwrap_or_default();
                    let user = json!({"type": "user", "sessionId": SID,
                        "timestamp": chrono::Utc::now(),
                        "message": {"role": "user", "content": prompt}});
                    let answer = json!({"type": "result", "sessionId": SID, "result": "답"});
                    append(&transcript, &[user, answer]);
                    session.report("working");
                    session.report("idle");
                }));
            }
            let scope = (rest, force_config_for_test(&config), open_admission());
            let mut rig = Self {
                core,
                idle,
                claude,
                handle,
                home,
                threads,
                config,
                boot: None,
                shared: runtime_on(&pool),
                _scope: scope,
                pool,
                db: Some(db),
                rt,
                _root: root,
            };
            rig.boot();
            rig
        }

        fn boot(&mut self) {
            self.boot = None;
            let snapshot = BootChannels::validate(&self.config).unwrap();
            self.boot = Some(test_override::force_boot(snapshot));
            self.shared = runtime_on(&self.pool);
        }

        fn restart(&mut self) {
            let record = self.record();
            let (logical, nonce) = (&record.owner.logical_key, &record.execution_nonce);
            adopted::forget(nonce);
            dedupe::release_herdr_execution(logical, nonce);
            dedupe::reset_state_for_tests();
            binding_events::forget_channel_for_tests(THREAD);
            self.boot();
            let provider = ProviderKind::Claude;
            let prepared = owner_execution::prepare(&provider, Some(&self.pool));
            self.rt.block_on(prepared);
        }

        fn adopt(&self, wanted: AdoptRequest) -> Result<Value, Refusal> {
            let request = AdoptRequest {
                parent_channel_id: Some(PARENT.to_string()),
                ..wanted
            };
            self.rt.block_on(async {
                let health = HealthRegistry::new();
                health.register("claude".into(), self.shared.clone()).await;
                adopt(&health, &self.pool, request).await
            })
        }

        fn refusal(&self, wanted: AdoptRequest) -> &'static str {
            self.adopt(wanted).unwrap_err().code
        }

        fn record(&self) -> HostedExecution {
            let read =
                sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id = $1");
            let read = read.bind(THREAD.to_string()).fetch_one(&self.pool);
            let raw: Option<Value> = self.rt.block_on(read).unwrap();
            match HostedRecord::decode(raw.as_ref()) {
                HostedRecord::Known(record) => *record,
                other => panic!("{other:?}"),
            }
        }

        fn store(&self, record: &HostedExecution) {
            let write =
                sqlx::query("UPDATE sessions SET hosted_execution = $1 WHERE channel_id = $2")
                    .bind(serde_json::to_value(record).unwrap())
                    .bind(THREAD.to_string())
                    .execute(&self.pool);
            assert_eq!(self.rt.block_on(write).unwrap().rows_affected(), 1);
        }

        fn say(&self, prompt: &str) -> Result<(), String> {
            let (provider, thread) = (ProviderKind::Claude, ChannelId::new(THREAD));
            let waits = first_input_waits(&self.shared, &provider, thread);
            assert!(!self.rt.block_on(waits), "{prompt} waits for its session");
            self.send(prompt)
        }

        fn send(&self, prompt: &str) -> Result<(), String> {
            let (provider, mode) = (ProviderKind::Claude, ExecutionMode::Interactive);
            let _owned = test_override::force_channels(&[(THREAD, ClaudeTui)]);
            let _writer = force_writer_accepts(Some(true));
            let logical = self.record().owner.logical_key;
            let key = build_namespaced_session_key(TOKEN, &provider, &logical);
            let judged =
                for_observation_in_mode(Some(&self.pool), &provider, THREAD, Some(&key), mode);
            let host = self.rt.block_on(judged);
            let turn = StreamingTurn::test_fixture(
                Some(&self.pool),
                &provider,
                &host,
                THREAD,
                Some(&logical),
                prompt,
            );
            let context = ProviderExecutionContext {
                provider: "claude".into(),
                session_key: Some(key.clone()),
                ..Default::default()
            };
            let (sender, _received) = std::sync::mpsc::channel();
            let _runtime = self.rt.enter();
            crate::services::platform::with_provider_execution_context(context, || {
                execute(turn, sender, None)
            })
        }

        fn typed(&self) -> Vec<Vec<String>> {
            let world = self.core.world();
            let typed = world.sessions.iter().map(|session| session.typed.clone());
            typed.collect()
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.boot = None;
            let (db, pool) = (self.db.take().unwrap(), self.pool.clone());
            self.rt.block_on(async {
                pool.close().await;
                db.drop().await;
            });
            let _ = self.claude.kill();
            let _ = self.claude.wait();
        }
    }

    fn keeps_its_one_thread(kind: HostKind) {
        let mut rig = Rig::start(kind);
        let mine = || AdoptRequest {
            session_id: Some(SID.into()),
            ..Default::default()
        };
        let named = || AdoptRequest {
            pane_id: Some(rig.handle.clone()),
            ..Default::default()
        };
        let twin = rig.core.open_outside("twin");
        assert_eq!(rig.refusal(mine()), "session_not_unique");
        rig.core.world().unreported = Some(1);
        let unread = rig.adopt(mine()).unwrap_err();
        assert_eq!(unread.code, "session_not_unique");
        assert!(unread.detail.contains(&twin), "{unread:?}");
        rig.core.world().sessions[1].live = false;

        let mut managed = run_claude(rig.home.parent().unwrap(), true);
        rig.core.world().foreground = Some(managed.id());
        assert_eq!(rig.refusal(named()), "agentdesk_session");
        rig.core.world().foreground = Some(rig.claude.id());
        managed.kill().unwrap();
        managed.wait().unwrap();
        assert_eq!(
            rig.threads.load(Ordering::SeqCst),
            0,
            "a refusal opens none"
        );

        rig.idle.reachable(false);
        assert_eq!(rig.refusal(mine()), "herdr_unavailable");
        rig.adopt(named()).unwrap();
        rig.idle.reachable(true);
        let record = rig.record();
        let at = record.location.clone().unwrap();
        assert_eq!(
            [&*at.host, &*at.execution_node, &*at.endpoint_config_key],
            [kind.as_str(), NODE, "core"]
        );
        assert_eq!(at.pane_id, rig.handle);
        record_source(&record).unwrap();
        let (store, era) = o_store_for_test(rig._root.path(), &[THREAD]);
        let mut seeded = store.open_channel(&era, THREAD).unwrap().unwrap();
        seeded.set_binding_checkpoint(1).unwrap();
        drop(seeded);
        rig.say("첫 글").unwrap();
        rig.say("둘째 글").unwrap();

        let running = CoreExecution::of(&record).unwrap();
        assert!(HostedRun::pin_cancel(&running, std::time::Duration::ZERO));
        let stopped = HostedRun::interrupt(&running);
        assert_eq!(stopped, Ok(HostMutation::Confirmed), "a pinned stop");
        let keys = rig.core.world().sessions[0].keys.clone();
        assert!(["esc", "escape"].contains(&keys.last().unwrap().as_str()));

        rig.core.reachable(false);
        assert!(rig.send("호스트가 끊긴 글").is_err());
        rig.core.reachable(true);
        talks(&rig.home, &rig.claude, &uuid());
        assert!(rig.send("다른 대화로 옮긴 뒤의 글").is_err());
        talks(&rig.home, &rig.claude, SID);

        rig.restart();
        let restored = cutover::boot_snapshot().unwrap().execution(THREAD).unwrap();
        assert_eq!(restored.permit.err(), None);
        rig.say("재시작 뒤의 글").unwrap();
        assert_eq!(rig.refusal(mine()), "source_already_bound");

        let mut reused = record.clone();
        reused.expected.as_mut().unwrap().provider_process.start = "linux-ticks:1".into();
        rig.store(&reused);
        rig.restart();
        assert!(rig.send("번호만 같은 프로세스의 글").is_err());
        rig.store(&record);
        rig.restart();
        assert!(CoreExecution::of(&record).unwrap().end().is_err());
        let released = unbind_offline(&rig.pool, ChannelId::new(THREAD));
        rig.rt.block_on(released).unwrap();
        assert_eq!(rig.record().state, HostedState::Retired);

        let kept = ["첫 글", "둘째 글", "재시작 뒤의 글"].map(String::from);
        assert_eq!(rig.typed(), [kept.to_vec(), Vec::new()]);
        let calls = rig.core.world().calls.clone();
        for effect in [
            "terminal.run",
            "terminal.kill",
            "session.create",
            "session.destroy",
        ] {
            assert!(!calls.iter().any(|call| call == effect), "{effect}");
        }
        assert_eq!(rig.claude.try_wait().unwrap(), None, "Claude still runs");
    }

    #[test]
    fn a_herdr_core_claude_keeps_its_one_thread_across_a_restart_pg() {
        if test_override::isolated_binding_case(concat!(
            module_path!(),
            "::a_herdr_core_claude_keeps_its_one_thread_across_a_restart_pg"
        )) {
            keeps_its_one_thread(HostKind::HerdrCore);
        }
    }

    #[test]
    fn a_rex_claude_keeps_its_one_thread_across_a_restart_pg() {
        if test_override::isolated_binding_case(concat!(
            module_path!(),
            "::a_rex_claude_keeps_its_one_thread_across_a_restart_pg"
        )) {
            keeps_its_one_thread(HostKind::Rex);
        }
    }
}
