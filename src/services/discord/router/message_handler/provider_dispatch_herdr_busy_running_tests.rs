//! Managed Busy input enters early and follows the verified source across session changes.
use super::*;
use crate::services::claude_tui::host_input::busy::BusyState;
use crate::services::discord::router::message_handler::provider_dispatch as dispatch;
use crate::services::tui_prompt_dedupe::{self, binding_events};
use crate::test_support::wait::await_within;

#[test]
fn closed_herdr_turn_registers_first_idle_input_without_transcript_pg() {
    use discord::queue_io::input_owner::origin::InputOrigin;

    let fx = Fixture::new("closed-idle-input", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::with_parked_writer(&fx, &started);
    intake.runtime.block_on(async {
        let provider = ProviderKind::Claude;
        let key = discord::adk_session::turn_session_key(
            &intake.shared,
            ChannelId::new(CHANNEL),
            &provider,
        )
        .await
        .unwrap();
        let host =
            crate::services::turn_host::for_turn(Some(&fx.pool), &provider, CHANNEL, Some(&key))
                .await;
        let observation =
            claude_handoff::observe_busy(CHANNEL, fx.logical(), &host, &intake.shared.token_hash);
        assert_eq!(observation.state(), BusyState::Idle);
        assert!(observation.transcript().is_none());
        let front = intake.front().await;
        let registered = dispatch::owner_input::owned_busy::running(
            Some(&intake.shared),
            &intake.mailbox,
            (&provider, InputOrigin::Discord),
            (CHANNEL, fx.logical(), &host),
            &front,
        )
        .await
        .expect("the first input after closure must not be held");
        assert!(registered.is_some());
    });
}

#[test]
fn approved_decision_joins_the_active_herdr_turn_once_pg() {
    use crate::db::decisions::{AttemptState, EventKind};
    let (result, sends, state) = decision_on_the_active_herdr_turn(EventKind::Selection, INPUT);
    assert_eq!((result, state), (Ok(()), AttemptState::Delivered));
    assert_eq!(sends.len(), 2);
    assert!(sends[0]["text"].as_str().unwrap().contains(INPUT));
    assert_eq!(sends[1]["keys"], json!(["enter"]));
}

#[test]
fn opinion_the_busy_frame_would_rewrite_waits_unsent_pg() {
    use crate::db::decisions::{AttemptState, EventKind};
    for raw in ["첫 줄\r\n둘째 ", "첫 줄\u{2028}둘째 "] {
        let (result, sends, state) = decision_on_the_active_herdr_turn(EventKind::Opinion, raw);
        assert!(result.is_err(), "{raw:?}");
        assert_eq!(
            (sends.len(), state),
            (0, AttemptState::NormalWait),
            "{raw:?}"
        );
    }
}

fn decision_on_the_active_herdr_turn(
    kind: crate::db::decisions::EventKind,
    input: &str,
) -> (
    Result<(), String>,
    Vec<Value>,
    crate::db::decisions::AttemptState,
) {
    use crate::db::decisions::{self, AttemptState};
    use discord::queue_io::input_owner::{admission::admit_with_context, start};

    let fx = Fixture::new("busy-decision", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let intake = Intake::new(&fx, &started);
    http_start::native_busy(&started);
    fx.rig.on_send(busy_submit_receipt(
        started.path.clone(),
        started.session.clone(),
    ));
    intake.runtime.block_on(async {
        let holder = intake.install_active_execution(&fx).await;
        let mailbox = &intake.mailbox;
        let event = decisions::test_support::insert_event(
            &fx.pool,
            (kind, CHANNEL, 7),
            input,
            "not_started",
        )
        .await;
        let approved = decisions::load_event(&fx.pool, event).await.unwrap();
        let mut context = json!({
            "origin":"headless", "source":decisions::SOURCE, "request_owner":7,
            "metadata":{"human_input":{
                "source":decisions::SOURCE, "origin_id":approved.unwrap().origin(),
                "author_discord_user_id":"7"
            }}
        });
        let (item, ticket) = start::original(mailbox, ("", CHANNEL, input), &mut context)
            .await
            .unwrap();
        assert!(
            decisions::reserve_first_attempt(&fx.pool, event, ticket.as_str())
                .await
                .unwrap()
        );
        assert!(
            decisions::advance(
                &fx.pool,
                event,
                (AttemptState::Resolving, AttemptState::NormalWait),
                context["turn_id"].as_str(),
                None,
            )
            .await
            .unwrap()
        );
        assert!(matches!(
            admit_with_context(mailbox, &item, ticket, context).await,
            OwnerAdmission::Accepted(_)
        ));
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let front = owner.front().ok_or("no front")?;
                assert!(owner.grant_front(&front)?);
                Ok(front)
            })
            .await
            .unwrap();
        let drive = source_retry_drive(&intake);
        let result = await_within((drive.handoff)(front), LIMIT).await;
        let state = decisions::state_of(&fx.pool, event).await.unwrap().unwrap();
        assert!(Arc::ptr_eq(
            &holder,
            &mailbox.cancel_token().await.unwrap().unwrap()
        ));
        let sends = fx.rig.sends()[before..].to_vec();
        (result.map_err(String::from), sends, state)
    })
}

#[test]
fn active_herdr_busy_input_rebinds_the_source_after_session_replacement_pg() {
    for case in [
        "missing",
        "old",
        "foreign",
        "unknown",
        "prompt",
        "capture-unavailable",
    ] {
        let fx = Fixture::with_root(
            &format!("busy-active-rebind-{case}"),
            None,
            crate::config::TestRuntimeRootGuard::new(),
        );
        let launcher = Arc::new(Launcher::default());
        let (_, started) = reconnect::launch(&fx, &launcher);
        let before = fx.rig.sends().len();
        let _registry = fx.rig.registry_on_this_thread();
        let _admission = open_admission();
        let intake = Intake::with_parked_writer(&fx, &started);
        let native = uuid();
        let path = started.path.with_file_name(format!("{native}.jsonl"));
        let working = json!({"type":"assistant","sessionId":native,"uuid":uuid(),
            "message":{"role":"assistant","content":[{"type":"text","text":"working"}]}});
        append(&path, std::slice::from_ref(&working));
        assert_eq!(
            started.hook(
                &fx,
                "PreToolUse",
                &json!({"session_id":native,"transcript_path":path})
            ),
            202
        );
        let binding = tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical()).unwrap();
        assert_eq!(binding.session_id.as_deref(), Some(native.as_str()));
        let pin = binding_events::pinned_source(CHANNEL, fx.logical())
            .unwrap()
            .unwrap();
        assert_eq!(pin.path, path);
        assert_eq!(pin.session_id, native);
        if case == "foreign" {
            std::fs::write(
                &path,
                format!(
                    "{}\n",
                    json!({"type":"assistant", "sessionId":uuid(),
                "message":{"role":"assistant","content":[]}})
                ),
            )
            .unwrap();
        } else if case == "unknown" {
            append(
                &path,
                &[json!({"type":"permission-mode","sessionId":native})],
            );
        } else if case == "prompt" {
            // What Claude writes after a submitted prompt, before the first reply record.
            let records = [
                "user",
                "file-history-snapshot",
                "last-prompt",
                "permission-mode",
            ]
            .map(|kind| json!({"type":kind,"sessionId":native,"message":{"content":"next"}}));
            append(&path, &records);
        }
        let heads = Arc::new(Mutex::new(Vec::<Value>::new()));
        let (seen, mailbox, runtime) = (
            heads.clone(),
            intake.mailbox.clone(),
            intake.runtime.handle().clone(),
        );
        let mut receipt = busy_submit_receipt(path.clone(), native.clone());
        fx.rig.on_send(move |params| {
            let snapshot = runtime
                .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
                .unwrap();
            seen.lock()
                .unwrap()
                .push(snapshot["head_injection"].clone());
            receipt(params);
        });
        intake.runtime.block_on(async {
            intake.install_holder(&fx, &started).await;
            if case == "missing" {
                let mut row =
                    inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                        .unwrap();
                row.output_path = None;
                row.session_id = None;
                inflight::save_inflight_state(&row).unwrap();
            }
            let front = intake.front().await;
            let host = crate::services::turn_host::for_turn(
                Some(&fx.pool),
                &ProviderKind::Claude,
                CHANNEL,
                inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                    .unwrap()
                    .session_key
                    .as_deref(),
            )
            .await;
            let expected = if case == "foreign" {
                BusyState::Held
            } else {
                BusyState::Busy
            };
            assert!(
                host::channel_accepts(CHANNEL),
                "{case}: source checks run under a ready O writer"
            );
            let observation = claude_handoff::observe_busy(
                CHANNEL,
                fx.logical(),
                &host,
                &intake.shared.token_hash,
            );
            assert_eq!(
                observation.state(),
                expected,
                "{case}: {:?}",
                observation.held_reason()
            );
            if case == "capture-unavailable" {
                fx.rig.answer("pane.read", json!({"type":"ok"}));
            }
            let result = await_within(
                dispatch::hand_busy(
                    (intake.mailbox.clone(), Some(fx.pool.clone())),
                    ProviderKind::Claude,
                    (CHANNEL, front),
                    Some(intake.shared.clone()),
                ),
                LIMIT,
            )
            .await;
            let sends = fx.rig.sends();
            if expected == BusyState::Held {
                assert!(result.is_err_and(|error| error.proof().no_key()), "{case}");
                assert_eq!(
                    sends.len(),
                    before,
                    "{case}: an unverified source cannot key the pane"
                );
            } else {
                assert_eq!(
                    result,
                    Ok(()),
                    "{case}: verified busy input must not wait for turn end"
                );
                assert_eq!(sends.len() - before, 2, "{case}: {sends:?}");
                assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
                assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
                assert_eq!(heads.lock().unwrap().len(), 2);
                for head in heads.lock().unwrap().iter() {
                    assert_eq!(head["attempt"]["source"]["session_id"], native);
                    assert_eq!(
                        head["attempt"]["source"]["transcript"],
                        path.to_str().unwrap()
                    );
                    assert_eq!(head["attempt"]["source"]["file"], json!([pin.dev, pin.ino]));
                }
                use crate::services::tui_turn_state::{
                    TuiTurnState, observe_claude_jsonl_running_turn_state,
                };
                let turn = observe_claude_jsonl_running_turn_state(&path);
                if case == "unknown" {
                    assert_eq!(turn, TuiTurnState::Unknown);
                } else {
                    assert!(turn.is_busy(), "{case}: {turn:?}");
                }
            }
            assert_eq!(intake.mailbox.has_active_turn().await, Ok(true));
        });
    }
}

impl Intake {
    pub(super) fn new(fx: &Fixture, started: &Started) -> Self {
        Self::verified(fx, started, Default::default())
    }

    pub(super) fn with_posts(fx: &Fixture, started: &Started, posts: Arc<Posts>) -> Self {
        Self::verified(fx, started, (None, posts))
    }

    pub(super) fn with_parked_writer(fx: &Fixture, started: &Started) -> Self {
        // Drive O to readiness, then leave its runtime parked during the input assertions.
        let writer_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        Self::verified(fx, started, (Some(writer_runtime), Arc::default()))
    }

    fn verified(
        fx: &Fixture,
        started: &Started,
        writer: (Option<tokio::runtime::Runtime>, Arc<Posts>),
    ) -> Self {
        assert_eq!(
            started.hook(
                fx,
                "Stop",
                &json!({"session_id":started.session,"transcript_path":started.path}),
            ),
            202,
            "the first native terminal's authentic Stop verifies the completed registration"
        );
        Self::with_launch(
            fx,
            started,
            ExpectedPin::Verified,
            Arc::default(),
            (false, None),
            writer,
        )
    }
}

pub(super) async fn ready_writer(
    parts: HostParts<SourceHost>,
    output_gate: Arc<http_start::OutputGate>,
    alarms: &Alarms,
    park: bool,
) -> Vec<ManagedWriterHandle> {
    let shared = parts.io.shared.clone();
    let gate = parts.gate.clone();
    let hosts = http_start::start_writer(parts, output_gate);
    assert_eq!(hosts.len(), 1, "the fixture starts a real O writer");
    gate.acquired();
    crate::test_support::wait::poll_within(
        async || {
            let ready = host::channel_accepts(CHANNEL);
            let initialized = !park
                || shared
                    .restart
                    .native_channel_owners
                    .get()
                    .and_then(|owners| owners.opened(CHANNEL))
                    .is_some_and(|owner| owner.try_lock().is_ok());
            (ready && initialized)
                .then_some(())
                .ok_or_else(|| format!("writer alarms: {:?}", alarms.0.lock().unwrap()))
        },
        LIMIT,
        "the O writer resumes its source",
    )
    .await
    .unwrap();
    hosts
}
