use crate::services::agent_protocol::StreamMessage;
use crate::services::claude::herdr_turn::{
    Attached, HerdrTurn, not_held, submit_for_test, submit_owned_for_test,
};
use crate::services::discord::health::v2_cold_bootstrap;
use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::krx_claude_tests::claude_herdr_first_input::{NONCE, bound_target};
use crate::services::session_host;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use std::sync::Arc;

fn pane(above: &str, input: &str) -> String {
    format!(
        "{above}\n\n────────────────────────────────────────────────────\n❯ {input}\n────────────────────────────────────────────────────\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
    )
}

#[test]
fn cold_herdr_submit_returns_before_source_and_emits_init_before_one_paste_enter() {
    run_case(false, false, false);
}

#[test]
fn cold_herdr_payload_commit_refusal_preserves_raw_and_hold_with_zero_keys() {
    run_case(true, false, false);
}

#[test]
fn claude_created_submit_worker_keeps_origin_clear_scope() {
    run_case(false, true, false);
}

#[test]
fn clear_between_claude_submit_check_and_effect_sends_no_keys() {
    run_case(false, false, true);
}

fn run_case(refuse_commit: bool, worker_clear: bool, clear_checked: bool) {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let context = rig.context(NONCE);
    rig.run_provider(&context, false);
    let logical = "cold-claude-submit";
    std::fs::write(
        session_host::session_temp_path(logical, "host_kind"),
        "herdr",
    )
    .unwrap();
    let (owner, target) = bound_target(&rig, logical, 1);
    rig.answer("pane.read", serde_json::json!({"type":"pane_read","read":{"pane_id":PANE,
        "source":"recent_unwrapped","text":pane("✻ Baked for 2s", ""),"revision":1,"truncated":false}}));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .on_thread_start(rig.thread_installer(NODE, KEY, rig.socket(), SESSION))
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/unused_cold_submit_test")
        .unwrap();
    let transcript = root.path().join("not-created.jsonl");
    crate::services::claude_tui::readiness::test_support::pre_source(logical, &transcript);
    let prompt = "reply _ literal\nattachment + voice";
    let attached = Attached::for_test(
        NONCE.into(),
        "cold-native".into(),
        transcript.clone(),
        target,
        true,
        false,
        worker_clear.then(|| (rig.socket().display().to_string(), PANE.into())),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(727398));
    runtime.block_on(v2_cold_fixture(&mailbox, root.path().join("herdr-owner.json"),serde_json::json!({"nonce":"claude-herdr-scope","provider":"claude","target":{"host":"herdr","owner":logical,"root":"test","execution_nonce":NONCE},"source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}),prompt.into(),727398)).unwrap();
    let socket = rig.socket().display().to_string();
    let commit_path = crate::config::runtime_root()
        .unwrap()
        .join("runtime/discord_pending_queue/cold-matrix/727398-herdr-owner.json");
    let effect_mailbox = mailbox.clone();
    let install_worker = rig.thread_installer(NODE, KEY, rig.socket(), SESSION);
    let (_, result) = runtime
        .block_on(v2_cold_bootstrap(
            &mailbox,
            1,
            std::sync::Arc::new(|| 10000),
            move |frame| {
                assert!(
                    crate::services::tui_input::human_frame::history::v2::scoped_source().is_some(),
                    "actual Claude Herdr submit requires exact source scope"
                );
                assert!(
                    crate::services::claude_tui::owner_input::active(),
                    "actual Claude Herdr submit requires owner scope"
                );
                crate::services::claude_tui::host_input::prepare_for_test(
                    attached.target_for_test(),
                    "memory-only",
                    "not submitted",
                )
                .unwrap();
                let preparing = tokio::runtime::Handle::current()
                    .block_on(effect_mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
                    .unwrap();
                assert_eq!(
                    preparing["head_injection"]["payload_window"]["kind"], "bootstrap",
                    "memory buffer cannot start payload confirmation"
                );
                assert!(preparing["head_injection"]["confirmation_deadline_ms"].is_null());
                let turn = HerdrTurn {
                    pool: &pool,
                    owner,
                    channel_id: 1,
                    endpoint: HerdrLaunchEndpoint {
                        execution_node: NODE.into(),
                        config_key: KEY.into(),
                        socket_addr: socket,
                        herdr_session: SESSION.into(),
                    },
                    row: None,
                    prompt: &frame,
                    working_dir: "/tmp",
                    session_id: None,
                    force_fresh: false,
                    system_prompt: None,
                    model: None,
                    effort: None,
                    hook_endpoint: None,
                    cancel: None,
                };
                owned_launch::with_attempt(
                    &turn.owner,
                    turn.channel_id,
                    clear_checked,
                    refuse_commit.then_some(commit_path.as_path()),
                    || {
                        if worker_clear {
                            let hook = owned_launch::worker(
                                turn.owner.clone(),
                                turn.channel_id,
                                frame.clone(),
                                install_worker,
                            );
                            submit_owned_for_test(
                                &turn,
                                hook,
                                (
                                    crate::services::claude_tui::owner_input::Lineage::Created,
                                    None,
                                ),
                                attached,
                                &tx,
                            )
                            .map(Some)
                        } else {
                            let result = submit_for_test(&turn, attached, &tx);
                            if result.is_ok() {
                                let clear = crate::services::herdr_launch::clear_epoch::begin_clear(
                                    &turn.owner.provider,
                                    &turn.owner.discord_token_hash,
                                    1,
                                );
                                assert!(
                                    !clear.overlapped_startup(),
                                    "physical submit ends startup before Source observation"
                                );
                            }
                            result
                        }
                    },
                )
            },
        ))
        .unwrap();
    let owner_snapshot = runtime
        .block_on(mailbox.v2_request(|s| s.as_ref().unwrap().json()))
        .unwrap();
    if worker_clear {
        assert!(
            rig.sends().is_empty(),
            "worker must retain the origin epoch scope"
        );
        let error = result.err().expect("worker must reject the origin epoch");
        assert!(error.contains("clear changed"), "{error}");
        return;
    }
    if clear_checked {
        assert!(
            rig.sends().is_empty(),
            "clear precedes actual Claude paste/Enter"
        );
        assert!(result.is_err());
        assert_eq!(
            owner_snapshot["head_injection"]["payload_window"]["kind"],
            "bootstrap"
        );
        return;
    }
    if refuse_commit {
        owned_launch::refused(
            &owner_snapshot,
            NONCE,
            prompt,
            rig.sends().len(),
            result.is_err(),
        );
        return;
    }
    assert_eq!(
        owner_snapshot["head_injection"]["payload_window"]["kind"], "started",
        "actual submit must commit payload in owner scope"
    );
    let submitted = result
        .unwrap()
        .expect("physical Herdr submit returns its observer");
    assert_eq!(submitted.before_for_test(), 0);
    assert!(!transcript.exists(), "Herdr submit cannot wait for Source");
    assert!(
        matches!(rx.try_recv(), Ok(StreamMessage::Init { .. })),
        "Init precedes input and observer"
    );
    let sends = rig.sends();
    assert_eq!(
        sends.len(),
        2,
        "Claude Herdr paste and Enter each occur once: {sends:?}"
    );
    let encoded = serde_json::to_string(&sends).unwrap();
    assert!(
        encoded.contains("attachment + voice") && encoded.contains("literal"),
        "Herdr keeps the prepared body"
    );
    assert!(
        not_held(NONCE).is_ok(),
        "applied Claude input releases its hold before observation"
    );
}

#[test]
fn cold_herdr_thread_first_reservation_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedRecord, HostedState, test_support,
    };
    use crate::services::claude::herdr_turn::{
        self,
        child::regression_tests::{bind_logged_for_test, fresh_for_test, recovered_for_test},
    };
    use crate::services::claude_tui::{readiness, transcript_tail::claude_transcript_path};
    use crate::services::discord::terminal_delivery_custody as custody;
    use crate::services::session_host::surface_policy::VerifiedSurface;
    use crate::services::session_host::{
        surface_policy::{Relation, force_relation_for_test},
        thread_host,
    };
    use crate::services::tui_o::{
        channel_policy::{Adoption, BootChannels},
        cutover::test_override,
    };
    use crate::services::tui_prompt_dedupe::{
        self as dedupe, binding_context::PreparedIncarnation, binding_events as p5,
    };
    use p5::{BindingEvent, BindingTarget, CauseSource, Proposal};
    use serde_json::json;
    let parent: u64 = 8_118_581;
    let root = tempfile::tempdir().unwrap();
    let root_guard = crate::config::set_agentdesk_root_for_test(root.path());
    custody::install_runtime_reads();
    let config = serde_json::from_value(json!({
        "server": {},
        "agents":[{"id":"a","name":"A","channels":{"claude":{"id":parent.to_string(),"runtime":"tui"}}}],
        "tui_o":{"writer":{"all_tui":false,"channels":[parent]}}
    })).unwrap();
    let boot = BootChannels::validate(&config)
        .unwrap()
        .adopted(Adoption::Committed);
    let override_guard = test_override::force_boot(boot.clone());
    let hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(parent, NODE)]);
    let endpoint = crate::services::turn_host::launch_endpoint(
        thread_host::reattach_route(parent).unwrap().endpoint,
    );
    let admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(true, Some(root.path().join("no-stop"))),
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let entered = runtime.enter();
    let db = runtime.block_on(crate::db::test_postgres_db::TestPostgresDb::create());
    let pool = runtime.block_on(db.connect_and_migrate());
    let previous = p5::test_root();
    p5::set_test_root(Some(root.path()));
    for (i, case) in [
        "cold",
        "reserved",
        "old_nonce",
        "append_error",
        "may_have_sent",
        "held_output",
        "empty",
    ]
    .into_iter()
    .enumerate()
    {
        let channel = parent + i as u64 + 1;
        let destination = serde_json::from_value(json!({
            "id":channel.to_string(), "parent_id":parent.to_string(), "type":11,"name":"fixture"
        }))
        .unwrap();
        let surface = VerifiedSurface::from_discord_for_test(
            &destination,
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        )
        .unwrap();
        assert!(boot.resolve_child_for_test(channel, surface, false));
        let relation = force_relation_for_test(channel, Relation::Child { parent });
        let rig = HerdrRig::start();
        let registry = rig.registry_as_on_this_thread(
            NODE,
            &endpoint.config_key,
            std::path::Path::new(&endpoint.socket_addr),
            &endpoint.herdr_session,
        );
        let logical = format!("AgentDesk-claude-s2-t{channel}");
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let native = uuid::Uuid::new_v4().to_string();
        let context = serde_json::from_value(json!({
            "schema":1, "provider":"claude", "created_at":chrono::Utc::now(),
            "execution_nonce":nonce, "tmux_session":logical, "channel_id":channel,
            "owner_runtime_root":session_host::current_tmux_owner_marker(), "host":NODE,
            "expected_native_session_id":native, "launch_mode":"fresh",
            "provider_root":root.path().join("projects"), "source_policy":format!("claude_thread_writer:{parent}")
        })).unwrap();
        let prepared = PreparedIncarnation::create(context).unwrap();
        rig.run_provider(&prepared.path, false);
        let path = claude_transcript_path(root.path(), &native, Some(root.path())).unwrap();
        let marker = session_host::session_temp_path(&logical, "spawn_nonce");
        std::fs::write(
            session_host::session_temp_path(&logical, "host_kind"),
            "herdr",
        )
        .unwrap();
        std::fs::write(&marker, &nonce).unwrap();
        let mut owner = test_support::owner(&channel.to_string());
        owner.logical_key.clone_from(&logical);
        owner.owner_node = NODE.into();
        owner.runtime_root = session_host::current_tmux_owner_marker();
        let mut record = test_support::pending(&owner, &nonce);
        let mut location = test_support::location(PANE);
        location.execution_node = NODE.into();
        location
            .endpoint_config_key
            .clone_from(&endpoint.config_key);
        location.socket_addr.clone_from(&endpoint.socket_addr);
        location.named_session.clone_from(&endpoint.herdr_session);
        record.location = Some(location);
        record.expected = Some(rig.expected(&nonce));
        runtime.block_on(sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution)
            VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)"
        ).bind(format!("claude/{}/{NODE}:{logical}", owner.discord_token_hash))
            .bind(&owner.discord_token_hash).bind(&owner.channel_id).bind(json!(record)).execute(&pool)).unwrap();
        let HostedLookup::Found(stored) = runtime.block_on(herdr_turn::load(&pool, &owner)) else {
            panic!("no child row");
        };
        let recovering = matches!(case, "reserved" | "may_have_sent");
        let turn = HerdrTurn {
            pool: &pool,
            owner,
            channel_id: channel,
            endpoint: endpoint.clone(),
            row: recovering.then_some(&stored.record),
            prompt: "one fresh input",
            working_dir: root.path().to_str().unwrap(),
            session_id: None,
            force_fresh: true,
            system_prompt: None,
            model: None,
            effort: None,
            hook_endpoint: None,
            cancel: None,
        };
        let attached = Attached::for_test(
            nonce.clone(),
            native.clone(),
            path.clone(),
            herdr_turn::gate(&record).unwrap(),
            false,
            false,
            Some((endpoint.socket_addr.clone(), PANE.into())),
        );
        dedupe::install_herdr_execution(&logical, &nonce);
        dedupe::admit_herdr_execution(&logical, &nonce);
        let proposal = Proposal {
            channel_id: channel,
            provider: "claude",
            tmux_session: &logical,
            session_id: Some(&native),
            path: path.to_str().unwrap(),
            replaced: None,
            cause: CauseSource::Launch,
            hook: None,
        };
        if matches!(case, "reserved" | "old_nonce" | "may_have_sent") {
            if case == "old_nonce" {
                std::fs::write(&marker, NONCE).unwrap();
            }
            p5::record_pending(&proposal).unwrap();
            std::fs::write(&marker, &nonce).unwrap();
            readiness::test_support::forget_session(&logical);
        }
        if case == "may_have_sent" {
            herdr_turn::hold_record::write(&herdr_turn::held_record_for_test(
                &logical,
                &attached,
                turn.prompt,
                0,
                chrono::Utc::now(),
            ))
            .unwrap();
        }
        if case == "held_output" {
            runtime
                .block_on(custody::persist(&logical, &json!({"channel_id":channel})))
                .unwrap();
        }
        if case == "empty" {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, []).unwrap();
        }
        if case == "append_error" {
            p5::APPEND_FAULT.set(Some("write"));
        }
        if !recovering {
            readiness::test_support::pre_source(&logical, &path);
        }
        rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,
            "source":"recent_unwrapped","text":pane("✻ Baked for 2s", ""),"revision":1,"truncated":false}}));
        let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = captured.clone();
        let log = p5::log_path(channel).unwrap().unwrap();
        rig.on_send(move |_| {
            let event = std::fs::read_to_string(&log)
                .ok()
                .and_then(|text| serde_json::from_str::<BindingEvent>(text.lines().last()?).ok());
            seen.lock().unwrap().push(event);
        });
        let (sender, _receiver) = std::sync::mpsc::channel();
        let input = if recovering {
            recovered_for_test(&turn, runtime.handle())
        } else {
            fresh_for_test(&turn, attached)
        };
        let result = input.and_then(|input| submit_for_test(&turn, input, &sender));
        p5::APPEND_FAULT.set(None);
        if matches!(case, "cold" | "reserved" | "empty") {
            assert!(result.unwrap().is_some(), "{case}");
            let seen = captured.lock().unwrap();
            assert!(!seen.is_empty() && seen.iter().all(|item| matches!(item,
                Some(event) if event.channel_id == channel && event.tmux_session == logical
                && event.execution_nonce.as_ref() == Some(&nonce)
                && matches!(&event.new, BindingTarget::Pending { payload_session_id,
                    payload_transcript_path:Some(expected) } if payload_session_id == &native && expected == proposal.path)
            )), "{case}: {seen:?}");
            assert_eq!(p5::records_strict(channel).unwrap().unwrap().len(), 1);
            assert!(matches!(
                thread_host::current_execution_cached(channel),
                thread_host::Execution::Unknown
            ));
            assert!(!runtime.block_on(bind_logged_for_test(&turn, &nonce)));
            if case == "empty" {
                let source =
                    crate::services::tui_o::shadow::binding_reader::source_id_for(&native, &path)
                        .unwrap();
                p5::record_verified(&proposal, &source).unwrap();
                assert!(!runtime.block_on(bind_logged_for_test(&turn, &nonce)));
            }
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                format!(
                    "{}\n",
                    json!({"type":"user","sessionId":native,
                "message":{"role":"user","content":turn.prompt}})
                ),
            )
            .unwrap();
            let source =
                crate::services::tui_o::shadow::binding_reader::source_id_for(&native, &path)
                    .unwrap();
            p5::record_verified(&proposal, &source).unwrap();
            assert!(runtime.block_on(bind_logged_for_test(&turn, &nonce)));
            assert!(
                matches!(runtime.block_on(herdr_turn::load(&pool, &turn.owner)), HostedLookup::Found(row)
                if matches!(&row.record, HostedRecord::Known(current) if current.state == HostedState::Bound
                    && current.execution_nonce == nonce))
            );
            assert!(matches!(
                thread_host::current_execution_cached(channel),
                thread_host::Execution::Herdr(_)
            ));
        } else {
            assert!(result.is_err() && rig.sends().is_empty(), "{case}");
            if matches!(case, "append_error" | "may_have_sent") {
                assert_eq!(std::fs::read_to_string(&marker).unwrap(), nonce, "{case}");
                assert!(
                    matches!(runtime.block_on(herdr_turn::load(&pool, &turn.owner)),
                    HostedLookup::Found(row) if matches!(&row.record, HostedRecord::Known(current)
                        if current.execution_nonce == nonce && current.state == HostedState::Pending)),
                    "{case}: refused or uncertain input must retain the current pane owner"
                );
            }
            if case == "may_have_sent" {
                assert!(not_held(&nonce).is_err());
            }
        }
        thread_host::record_judged(
            channel,
            &crate::services::provider::ProviderKind::Claude,
            None,
        );
        dedupe::release_herdr_execution(&logical, &nonce);
        readiness::test_support::forget_session(&logical);
        drop((registry, relation));
    }
    p5::set_test_root(previous.as_deref());
    runtime.block_on(async {
        pool.close().await;
        db.drop().await;
    });
    drop((entered, admission, hosts, override_guard, root_guard));
}

pub(super) mod owned_launch {
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::{
        claude_tui::{guarded_outcome::SubmissionError, owner_input::LaunchHook},
        discord::runtime_store::durable_probe::{Plan, Step, Watch},
        herdr_launch::clear_epoch::{
            self,
            test_support::{Point, watch},
        },
    };
    use std::sync::{Arc, Mutex};
    fn clear(owner: &HostedOwner, channel: u64) -> clear_epoch::ClearGuard {
        clear_epoch::begin_clear(&owner.provider, &owner.discord_token_hash, channel)
    }
    pub(crate) fn with_attempt<R>(
        owner: &HostedOwner,
        channel: u64,
        clear_checked: bool,
        fail_sync: Option<&std::path::Path>,
        submit: impl FnOnce() -> R,
    ) -> R {
        let launching = clear_epoch::Launching::enter_for_test(owner).unwrap();
        let saved = Arc::new(Mutex::new(None));
        let check = clear_checked.then(|| {
            let saved = saved.clone();
            let watched = owner.clone();
            watch(owner, Point::Checked, move || {
                *saved.lock().unwrap() = Some(clear(&watched, channel))
            })
        });
        let failure = fail_sync.map(|path| {
            Watch::new(
                path,
                Plan {
                    fail: vec![Step::ParentSync],
                    ..Default::default()
                },
            )
        });
        let result = submit();
        drop((failure, check, saved, launching));
        result
    }
    pub(crate) fn worker(
        owner: HostedOwner,
        channel: u64,
        frame: String,
        install: impl FnOnce() + Send + 'static,
    ) -> LaunchHook {
        let runtime = tokio::runtime::Handle::current();
        Box::new(move |_, _, _, _, submit| {
            let clearing = clear(&owner, channel);
            let result = adk_test_support::test_support::wait::join_within(
                std::thread::spawn(move || {
                    install();
                    let entered = runtime.enter();
                    let result = submit(frame).map_err(SubmissionError::into_legacy);
                    drop(entered);
                    result
                }),
                std::time::Duration::from_secs(10),
            );
            drop(clearing);
            result
        })
    }
    pub(crate) fn refused(
        snapshot: &serde_json::Value,
        nonce: &str,
        prompt: &str,
        keys: usize,
        failed: bool,
    ) {
        assert_eq!(keys, 0);
        assert!(failed);
        let head = &snapshot["head_injection"];
        assert_eq!(head["payload_window"]["kind"], "bootstrap");
        assert_eq!(head["original"]["text"], prompt);
        assert!(crate::services::claude::herdr_turn::not_held(nonce).is_err());
    }
}
