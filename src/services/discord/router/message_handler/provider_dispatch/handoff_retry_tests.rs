use super::super::super::owner_input::herdr_tests::{
    HerdrOwner, ObservedRegistration as Registration, live_source,
};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    self as hosted, HostedObservation, HostedState,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::codex_tui::busy_inject::{TurnVerdict, read_turn};
use crate::services::discord::queue_io::input_owner::origin::InputOrigin;
use crate::services::discord::queue_io::input_owner::{
    claude_handoff, drive::test_clock, notice, target,
};
use crate::services::session_host::herdr_socket_rig_tests::NODE;
use crate::services::tui_prompt_dedupe::{
    TuiRuntimeBinding, clear_tmux_runtime_binding, register_tmux_runtime_binding,
};
use crate::services::turn_host::{HerdrTurnPlan, TurnHost};
use crate::test_support::wait::{WAIT_CAP, await_within};
use serde_json::Value;

#[derive(Clone, Default)]
pub(super) struct Trace(pub(super) Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Trace {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
async fn state(mailbox: &ChannelMailboxHandle) -> Value {
    mailbox
        .v2_request(|slot| slot.as_ref().ok_or("owner")?.json())
        .await
        .unwrap()
}
async fn grant(mailbox: &ChannelMailboxHandle) -> Front {
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("owner")?;
            let front = owner.front().ok_or("front")?;
            owner.grant_front(&front)?;
            Ok(front)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn restored_ended_retired_launch_retries_backoff_then_retains_and_notifies_once_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Claude;
    let channel = ChannelId::new(8_146_001);
    let message = 8_146_011;
    let logical = "handoff-launch-retry";
    let key = format!("claude/{}/test-node:{logical}", shared.token_hash);
    let mut owner = hosted::test_support::owner(&channel.get().to_string());
    owner.discord_token_hash = shared.token_hash.clone();
    owner.logical_key = logical.into();
    let record = hosted::test_support::record(&owner, "retired-nonce", HostedState::Retired);
    sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,hosted_execution) VALUES ($1,'claude','idle','discord_channel',$2,$3,$4)")
        .bind(&key).bind(&shared.token_hash).bind(channel.to_string()).bind(serde_json::to_value(record).unwrap()).execute(&pool).await.unwrap();
    let hosted::HostedLookup::Found(row) =
        hosted::load_hosted_execution_pg(&pool, hosted::HostedLookupKey::SessionKey(&key)).await
    else {
        panic!("retired row")
    };
    let _host = claude_handoff::tests::force_host(channel.get(), key.clone(), row);
    let mailbox = shared.mailbox(channel);
    let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, &shared.token_hash, None);
    let (path, namespace) =
        crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
    mailbox
        .v2_adopt(path.clone(), namespace.clone())
        .await
        .unwrap();
    let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,"message_id":message,"channel_id":channel.get(),"queued_generation":7,"text":"launch original, exact bytes"})).unwrap();
    mailbox
        .v2_admit_ticket(original.clone(), "handoff-original".into())
        .await
        .unwrap();
    let first = grant(&mailbox).await;
    let raw = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            let journal = owner.begin_handoff(&first, logical.into(), key)?;
            owner.handoff_ended(&journal.id)?;
            owner.json()
        })
        .await
        .unwrap();
    // Restore exactly the older ended journal format, with no deadline field.
    let mut old = raw;
    old["unfinished_handoff"]
        .as_object_mut()
        .unwrap()
        .remove("retry_after_ms");
    std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    mailbox
        .v2_adopt(path.clone(), namespace.clone())
        .await
        .unwrap();
    let (wake, mut woke) = tokio::sync::mpsc::unbounded_channel();
    let mut clock = test_clock::handoff(channel.get(), claude_handoff::now_ms());
    counted::set_owner_wake_for_tests(
        channel,
        Some(Arc::new(move || {
            let _ = wake.send(claude_handoff::retry_now_ms(channel));
        })),
    );
    let _scope = Scope(channel);
    let trace = Trace::default();
    let writer = trace.clone();
    crate::logging::test_capture::pin_callsite_interest();
    let _tracing = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    for attempt in 1..=5 {
        let front = grant(&mailbox).await;
        assert_eq!(front.1.message_id, message);
        assert_eq!(
            claude_handoff::prepare(
                Some(&shared),
                &mailbox,
                &ProviderKind::Claude,
                channel.get(),
                &front,
                claude_handoff::Start::Person
            )
            .await,
            Ok(true)
        );
        let claim = claim_turn(&mailbox, message, &front)
            .await
            .unwrap()
            .unwrap();
        assert!(
            claim.followers().is_empty(),
            "a new suffix never inherits the original's failure budget"
        );
        let duplicate = Failure::claimed(&mailbox, &claim);
        let before = claude_handoff::retry_now_ms(channel);
        assert_eq!(
            Failure::claimed(&mailbox, &claim)
                .commit(
                    Kind::Opaque,
                    "herdr launch auth_overlay: forced launch failure".into(),
                    Ok(None),
                    Some(shared.clone()),
                    channel,
                    None
                )
                .await
                .unwrap(),
            Some(attempt == 5)
        );
        assert_eq!(
            duplicate
                .commit(
                    Kind::Opaque,
                    "late duplicate".into(),
                    Ok(None),
                    Some(shared.clone()),
                    channel,
                    None
                )
                .await
                .unwrap(),
            None
        );
        let snapshot = state(&mailbox).await;
        if attempt == 5 {
            assert!(snapshot["unfinished_handoff"].is_null());
            assert_eq!(snapshot["retained_inputs"].as_array().unwrap().len(), 1);
            assert_eq!(
                snapshot["retained_inputs"][0]["input"]["original"],
                serde_json::to_value(&original).unwrap()
            );
            assert_eq!(
                snapshot["retained_inputs"][0]["reason"]["start_failure"]["failures"],
                5
            );
            assert_eq!(
                snapshot["retained_inputs"][0]["disposition"],
                "known_not_sent"
            );
            break;
        }
        assert_eq!(snapshot["unfinished_handoff"]["failures"], attempt);
        assert_eq!(
            snapshot["items"][0],
            serde_json::to_value(&original).unwrap()
        );
        assert!(snapshot["retained_inputs"].as_array().unwrap().is_empty());
        let due = snapshot["unfinished_handoff"]["retry_after_ms"]
            .as_u64()
            .unwrap();
        let delay = 1_000u64 << attempt;
        assert_eq!(due, before + delay);
        if attempt == 1 {
            let mut following = original.clone();
            following.message_id += 1;
            following.text = "following input".into();
            mailbox
                .v2_admit_ticket(following, "handoff-following".into())
                .await
                .unwrap();
        }
        await_within(
            async {
                loop {
                    let armed = clock.armed.recv().await.unwrap();
                    if armed == due {
                        break;
                    }
                    // A timer carried over from the preceding wake re-reads the deadline.
                    let now = claude_handoff::retry_now_ms(channel);
                    assert!((now..due).contains(&armed), "armed {armed}, due {due}");
                    clock.advance_to(armed);
                }
            },
            WAIT_CAP,
        )
        .await;
        // Re-adopt while the retry is pending to verify the persisted deadline and failure budget.
        mailbox
            .v2_adopt(path.clone(), namespace.clone())
            .await
            .unwrap();
        let restored = state(&mailbox).await;
        assert_eq!(
            restored["unfinished_handoff"],
            snapshot["unfinished_handoff"]
        );
        assert_eq!(restored["items"][0], snapshot["items"][0]);
        clock.advance_to(due - 1);
        let front = grant(&mailbox).await;
        assert!(
            claude_handoff::prepare(
                Some(&shared),
                &mailbox,
                &ProviderKind::Claude,
                channel.get(),
                &front,
                claude_handoff::Start::Person
            )
            .await
            .is_err(),
            "an unrelated early wake cannot launch"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), woke.recv())
                .await
                .is_err(),
            "no immediate wake on launch failure"
        );
        clock.advance_to(due);
        assert_eq!(await_within(woke.recv(), WAIT_CAP).await, Some(due));
    }
    let snapshot = state(&mailbox).await;
    let retained = snapshot["retained_inputs"][0].clone();
    assert_eq!(
        notice::drain_synchronously_for_tests(&pool, &mailbox, "claude", channel.get())
            .await
            .unwrap(),
        1
    );
    crate::services::discord::queue_io::retained_notice::enqueue(
        &pool,
        "claude",
        channel.get(),
        &namespace,
        &retained,
    )
    .await
    .unwrap();
    assert_eq!(
        notice::drain_synchronously_for_tests(&pool, &mailbox, "claude", channel.get())
            .await
            .unwrap(),
        0
    );
    let posts: Vec<String> = sqlx::query_scalar(
        "SELECT content FROM message_outbox WHERE target=$1 AND source='retained_input_notice'",
    )
    .bind(format!("channel:{channel}"))
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].contains("다음 입력은 계속 처리합니다"));
    assert_eq!(
        state(&mailbox).await["retained_inputs"][0]["notice"]["enqueued"],
        true
    );
    let front = grant(&mailbox).await;
    assert_eq!(front.1.message_id, message + 1);
    assert_eq!(
        claude_handoff::prepare(
            Some(&shared),
            &mailbox,
            &ProviderKind::Claude,
            channel.get(),
            &front,
            claude_handoff::Start::Person
        )
        .await,
        Ok(false),
        "Retired starts no new migration journal"
    );
    let claim = claim_turn(&mailbox, message + 1, &front)
        .await
        .unwrap()
        .unwrap();
    mailbox
        .v2_request(move |slot| {
            slot.as_mut()
                .unwrap()
                .complete_claimed_locally((claim.front(), claim.number()), 0)
        })
        .await
        .unwrap();
    let snapshot = state(&mailbox).await;
    assert!(snapshot["items"].as_array().unwrap().is_empty());
    assert_eq!(snapshot["retained_inputs"].as_array().unwrap().len(), 1);
    let log = String::from_utf8(trace.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("channel_id=8146001"), "{log}");
    assert!(log.contains("front_id=8146011"), "{log}");
    assert!(log.contains("stage=\"provider_start\""), "{log}");
    assert!(log.contains("auth_overlay: forced launch failure"), "{log}");
    pool.close().await;
    db.drop().await;
}

/// A rollout whose model turn `turn` still runs.
fn rollout(dir: &std::path::Path, native: &str, turn: &str) -> std::path::PathBuf {
    let path = dir.join(format!("rollout-2026-11-26T09-13-34-{native}.jsonl"));
    let event = |payload: Value| format!("{}\n", json!({"type":"event_msg","payload":payload}));
    let context = json!({"type":"turn_context","payload":{"turn_id":turn,
        "sandbox_policy":{"type":"danger-full-access"}}});
    let body = event(json!({"type":"task_started","turn_id":turn,"root_turn_id":turn}))
        + &format!("{context}\n")
        + &event(json!({"type":"item_completed","turn_id":turn,"item":{"type":"UserMessage"}}));
    std::fs::write(&path, body).unwrap();
    path
}

fn bind(logical: &str, kind: RuntimeHandoffKind, path: &std::path::Path, native: Option<&str>) {
    let binding = TuiRuntimeBinding {
        runtime_kind: kind,
        output_path: path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: native.map(str::to_owned),
        last_offset: 0,
        relay_last_offset: None,
    };
    register_tmux_runtime_binding(logical, binding);
}

/// The row a turn on `logical` holds as intake seeded it; on Herdr it names no path.
fn row(logical: &str, output: Option<String>) -> InflightTurnState {
    let text = "turn a".to_string();
    let native = Some("row-native".to_string());
    let (name, tmux) = (Some("adk-cdx".to_string()), Some(logical.to_string()));
    InflightTurnState::new(
        ProviderKind::Codex,
        8_426,
        name,
        7,
        1,
        0,
        text,
        native,
        tmux,
        output,
        None,
        0,
    )
}

fn host(owner: &HerdrOwner, provider: &str, state: HostedState) -> TurnHost {
    let row = Some(HostedObservation::known_fixture(
        owner.record(provider, state),
    ));
    TurnHost::Herdr(Box::new(HerdrTurnPlan {
        endpoint: owner.endpoint(),
        row,
        bootstrap: false,
    }))
}

fn source(
    provider: ProviderKind,
    host: &TurnHost,
    row: &InflightTurnState,
) -> Option<(String, Option<String>)> {
    let session = row.tmux_session_name.clone().unwrap_or_default();
    live_source(provider, host, &session, row)
}

/// Clear, first turn, busy input on Herdr: the binding a clear left (A) is never read while the
/// row is Pending, and the Bound row's front registers the new rollout B.
#[test]
fn a_bound_codex_herdr_front_reads_the_rollout_its_attach_proved() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let owner = HerdrOwner::start("codex", 8_426_101);
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(owner.channel, NODE)]);
    let _registry = owner.rig.registry_on_this_thread();
    let _entered = owner.runtime.enter();
    let (old_native, new_native) = ("aaaa-8426", "bbbb-8426");
    let old = rollout(owner._dir.path(), old_native, "turn-a");
    let new = rollout(owner._dir.path(), new_native, "turn-b");
    let inflight = row(&owner.logical, None);
    let kind = ("codex", InputOrigin::Discord, true);
    // Contract GREEN before and after: a Pending row is Absent, so the front is never handed in.
    bind(
        &owner.logical,
        RuntimeHandoffKind::CodexTui,
        &old,
        Some(old_native),
    );
    let pending = host(&owner, "codex", HostedState::Pending);
    assert_eq!(source(ProviderKind::Codex, &pending, &inflight), None);
    let at = (&pending, owner.logical.as_str(), None);
    let registered = Registration::observed(owner.mailbox.clone(), kind, at, &owner.original, None);
    assert_eq!(registered.unwrap().phase, target::Phase::Absent);
    // RED before the fix: Codex took only the empty row path, so the transcript was "" and the
    // busy route answered NotSent("busy_turn: transcript unavailable").
    bind(
        &owner.logical,
        RuntimeHandoffKind::CodexTui,
        &new,
        Some(new_native),
    );
    let bound = host(&owner, "codex", HostedState::Bound);
    let chosen = source(ProviderKind::Codex, &bound, &inflight);
    assert_eq!(
        chosen,
        Some((new.display().to_string(), Some(new_native.to_string())))
    );
    let live = chosen
        .as_ref()
        .map(|(path, native)| (path.as_str(), native.as_deref()));
    let at = (&bound, owner.logical.as_str(), live);
    let registered = Registration::observed(owner.mailbox.clone(), kind, at, &owner.original, None);
    let registered = registered.unwrap();
    assert_eq!(registered.phase, target::Phase::Busy);
    assert_eq!(registered.transcript, new, "CodexInput.rollout is B");
    assert_eq!(registered.attempt["source"]["session_id"], new_native);
    let turn = Some(TurnVerdict::KnownModelTurn("turn-b".into()));
    assert_eq!(read_turn(&registered.transcript), turn);
    clear_tmux_runtime_binding(&owner.logical);
}

/// Contract GREEN before and after: without a proved CodexTui source the Bound front reads no
/// turn (NotSent "busy_turn: transcript unavailable"), and a Claude front never takes it.
#[test]
fn a_bound_herdr_front_without_a_proved_codex_source_reads_no_turn() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let owner = HerdrOwner::start("codex", 8_426_103);
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(owner.channel, NODE)]);
    let _registry = owner.rig.registry_on_this_thread();
    let _entered = owner.runtime.enter();
    let path = rollout(owner._dir.path(), "dddd-8426", "turn-d");
    let inflight = row(&owner.logical, None);
    let bound = host(&owner, "codex", HostedState::Bound);
    clear_tmux_runtime_binding(&owner.logical);
    assert_eq!(
        source(ProviderKind::Codex, &bound, &inflight),
        None,
        "no binding"
    );
    let unproved = [
        (RuntimeHandoffKind::CodexTui, None),
        (RuntimeHandoffKind::ClaudeTui, Some("dddd-8426")),
    ];
    for (kind, native) in unproved {
        bind(&owner.logical, kind, &path, native);
        assert_eq!(
            source(ProviderKind::Codex, &bound, &inflight),
            None,
            "{kind:?} {native:?}"
        );
    }
    bind(
        &owner.logical,
        RuntimeHandoffKind::CodexTui,
        &path,
        Some("dddd-8426"),
    );
    let claude = host(&owner, "claude", HostedState::Bound);
    assert_eq!(
        source(ProviderKind::Claude, &claude, &inflight),
        None,
        "Claude never reads it"
    );
    let at = (&bound, owner.logical.as_str(), None);
    let kind = ("codex", InputOrigin::Discord, true);
    let registered = Registration::observed(owner.mailbox.clone(), kind, at, &owner.original, None);
    assert_eq!(read_turn(&registered.unwrap().transcript), None);
    clear_tmux_runtime_binding(&owner.logical);
}

mod clock_tests {
    //! A Decision start waiting before any reserve behind a durable external row keeps its delay
    //! clock unless a live turn holds the channel; with the staged policy off the wait times nothing.
    use super::super::super::super::owner_drive_for_test as owner_drive;
    use super::{CancelToken, ChannelId, PendingQueueItem, ProviderKind};
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    use crate::services::discord::inflight::{InflightTurnState, TurnSource, save_inflight_state};
    use crate::services::discord::queue_io::input_owner::admission::{
        Admission, AdmissionTicket, admit_with_context,
    };
    use crate::services::discord::queue_io::input_owner::drive::Handoff;
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use serde_json::json;

    const START_WAITS: &str = "NotSent(\"synthetic_waits_idle\")";

    /// Seeds the channel's durable row: a prior process's Herdr row AgentDesk started ("prior") or
    /// did not ("prior-external"), an unreadable file ("unread"), or a live turn's own ("live").
    fn seed(channel: u64, row: &str) {
        if row == "unread" {
            let root = crate::services::discord::runtime_store::discord_inflight_root().unwrap();
            std::fs::create_dir_all(root.join("claude")).unwrap();
            std::fs::write(root.join("claude").join(format!("{channel}.json")), "{").unwrap();
            return;
        }
        let (k, c, t) = (ProviderKind::Claude, channel, "native".to_string());
        let mut state =
            InflightTurnState::new(k, c, None, 7, c, c + 1, t, None, None, None, None, 0);
        if row != "prior" {
            state.turn_source = TurnSource::ExternalInput;
        }
        if row != "live" {
            state.born_generation = 0;
            state.hosted_execution_nonce = Some("prior".into());
        }
        save_inflight_state(&state).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_decision_start_keeps_its_delay_clock_behind_a_prior_process_herdr_row() {
        const EARLIER: &str = "busy_readiness_unproven";
        let _root = crate::config::TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
        let context = json!({"origin":"headless","source":"decision","metadata":{"human_input":
            {"origin_id":"decision:00000000-0000-4000-8000-000000008459"}}});
        for (channel, row, on, kept) in [
            (8_459_271_u64, "prior", true, Some(EARLIER)),
            (8_459_272, "unread", true, Some("start_unproven")),
            (8_459_273, "prior-external", true, Some(EARLIER)),
            (8_459_274, "live", true, None),
            (8_459_275, "live", false, Some(EARLIER)),
            (8_459_276, "active", true, None),
        ] {
            let _switch = on.then(|| force_pre_key_hold_for_test(channel));
            let mailbox = registry.handle(ChannelId::new(channel));
            let path = dir.join(format!("claude/start-clock/{channel}.json"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            mailbox.v2_adopt(path, "input-owner".into()).await.unwrap();
            let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
                "message_id":channel,"channel_id":channel,"source_message_ids":[channel],
                "queued_generation":1,"text":"decided"}))
            .unwrap();
            let ticket = AdmissionTicket::new();
            let admitted = admit_with_context(&mailbox, &original, ticket, context.clone()).await;
            assert!(matches!(admitted, Admission::Accepted(_)), "{row}");
            if row == "active" {
                use poise::serenity_prelude::{MessageId, UserId};
                let (token, by) = (std::sync::Arc::new(CancelToken::new()), UserId::new(7));
                let live = mailbox.restore_active_turn(token, by, MessageId::new(9));
                live.await;
            } else {
                seed(channel, row);
            }
            // Every row but the unread one was already timed by an earlier unproven wait.
            if kept != Some("start_unproven") {
                let earlier = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("no owner")?;
                    let front = owner.front().ok_or("no front")?;
                    owner.hold_readiness(&front, EARLIER, 1_000).map(drop)
                });
                earlier.await.unwrap();
            }
            let idle: Handoff = std::sync::Arc::new(|_| Box::pin(async { Err("idle".into()) }));
            let at = (ProviderKind::Claude, channel);
            let drive = owner_drive((mailbox.clone(), None), at, idle, None);
            let mut clocks = Vec::new();
            for pass in 0..2 {
                let front = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("no owner")?;
                    let front = owner.front().ok_or("no front")?;
                    owner.grant_front(&front)?;
                    Ok(front)
                });
                let result = (drive.handoff)(front.await.unwrap()).await;
                assert_eq!(result, Err(START_WAITS.to_string()), "{row} pass {pass}");
                let state = mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
                let state = state.await.unwrap();
                let holds = state["readiness_holds"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let causes: Vec<_> = holds.iter().map(|hold| hold["cause"].as_str()).collect();
                let expected: Vec<_> = kept.iter().map(|cause| Some(*cause)).collect();
                assert_eq!(causes, expected, "{row} on={on} pass {pass}: {state}");
                clocks.push(holds.first().map(|hold| hold["started_at_ms"].clone()));
            }
            assert_eq!(clocks[0], clocks[1], "{row}: one clock across passes");
            let earlier = kept != Some(EARLIER) || clocks[0] == Some(json!(1_000));
            assert!(earlier, "{row}: the earlier clock");
        }
    }
}

mod held_once_tests {
    //! A person's refused front owes its hold-notice candidate and handback marker once per
    //! hold, however often the owner drive re-judges it; A→B→A is a new hold each time.
    use super::super::super::super::owner_drive_for_test as owner_drive;
    use super::super::super::super::owner_input::held_effects::spy;
    use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
    use crate::services::discord::queue_io::input_owner::drive::{self, Front, Handoff};
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::{PendingQueueItem, QueuePersistenceContext};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::{ChannelId, MessageId};
    use serde_json::json;
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, Mutex};
    use tokio::sync::Notify;

    type Requests = Arc<Mutex<Vec<String>>>;

    /// A Discord REST client whose every request is recorded and whose every post fails.
    async fn failing_rest(
        on_first_post: impl FnOnce() + Send + 'static,
    ) -> (Requests, Arc<crate::services::discord::serenity::Http>) {
        use axum::http::{Method, StatusCode, Uri};
        let requests = Requests::default();
        let seen = requests.clone();
        let on_first_post = Arc::new(Mutex::new(Some(on_first_post)));
        let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
            seen.lock()
                .unwrap()
                .push(format!("{method} {}", uri.path()));
            if method == Method::POST
                && let Some(on_post) = on_first_post.lock().unwrap().take()
            {
                on_post();
            }
            async { StatusCode::INTERNAL_SERVER_ERROR }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = crate::services::discord::serenity::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build();
        (requests, Arc::new(http))
    }

    #[tokio::test]
    async fn hold_effects_run_once_per_writer_generation_even_when_the_writer_changes_mid_notice() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (channel, message) = (100_000_008_458_300, 100_000_008_458_301_u64);
        // The owner's notice and marker read the channel through the runtime's own mailbox.
        let shared = crate::services::discord::make_shared_data_for_tests();
        let readiness = crate::services::tui_o::writer::host::process_readiness();
        let writer = readiness.claim_for_test(channel);
        let old_host = readiness.hosted_by(channel).unwrap();
        let new_writer = Arc::new(Mutex::new(None));
        let replacement = new_writer.clone();
        let (requests, http) = failing_rest(move || {
            drop(writer);
            *replacement.lock().unwrap() = Some(readiness.claim_for_test(channel));
            assert_ne!(readiness.hosted_by(channel), Some(old_host));
        })
        .await;
        let _rest = crate::services::discord::shared_state::test_rest::install(http.clone());
        shared.turn_view_reconciler.record_test_reactions(http);
        let mailbox = shared.mailbox(ChannelId::new(channel));
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
        let path = dir.join(format!("codex/held-once/{channel}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        mailbox
            .v2_adopt(path.clone(), "input-owner".into())
            .await
            .unwrap();
        let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
            "message_id":message,"channel_id":channel,"source_message_ids":[message],
            "queued_generation":1,"text":"held person input","queue_notice_claimed":false}))
        .unwrap();
        let admitted = admit(&mailbox, &original, AdmissionTicket::new()).await;
        assert!(matches!(
            admitted,
            crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
        ));

        // Five looks under one Modal hold whose detail changes, CopyMode, Modal and a repeat; a
        // ninth look's reach proves the eighth settled, and it waits until all is observed.
        const HOLDS: [&str; 8] = [
            "Modal: /tmp/pane-a 1",
            "Modal: /tmp/pane-b 2",
            "Modal: /tmp/pane-c 3",
            "Modal: /tmp/pane-d 4",
            "Modal: /tmp/pane-e 5",
            "CopyMode",
            "Modal",
            "Modal: /tmp/pane-f 6",
        ];
        let (look, mut looks) = tokio::sync::mpsc::unbounded_channel();
        let observed = Arc::new(Notify::new());
        let (held, release) = (mailbox.clone(), observed.clone());
        let sequence = std::sync::atomic::AtomicUsize::new(0);
        let idle: Handoff = Arc::new(move |front: Front| {
            let index = sequence.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (look, held) = (look.clone(), held.clone());
            let release = release.clone();
            Box::pin(async move {
                let _ = look.send(index);
                await_within(release.notified(), WAIT_CAP).await;
                let Some(hold) = HOLDS.get(index) else {
                    let ctx = QueuePersistenceContext::new(&ProviderKind::Codex, "held", None);
                    let id = MessageId::new(front.1.message_id);
                    held.cancel_queued_primary_message(id, ctx).await;
                    return Ok(());
                };
                let held = held.v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front));
                held.await.unwrap();
                Err(format!("NotSent({hold:?})"))
            })
        });
        let at = (ProviderKind::Codex, channel);
        let drive = owner_drive((mailbox.clone(), None), at, idle, Some(shared.clone()));
        // After each look settled: the queue file's inode and bytes, REST requests, reaction ops.
        let mut after = Vec::new();
        for index in 0..=HOLDS.len() {
            drive::wake(drive.clone());
            assert_eq!(await_within(looks.recv(), WAIT_CAP).await, Some(index));
            let file = (
                std::fs::metadata(&path).unwrap().ino(),
                std::fs::read(&path).unwrap(),
            );
            let rest = requests.lock().unwrap().clone();
            let ops = shared.turn_view_reconciler.ops();
            let marks = ops.iter().filter(|op| op.add && op.emoji == '📬');
            let marks = marks
                .filter(|op| op.target.message_id.get() == message)
                .count();
            after.push((file, rest, (ops.len(), marks), spy::seen(channel)));
            observed.notify_one();
        }
        assert!(new_writer.lock().unwrap().is_some());
        assert_eq!(
            after[2].3,
            (2, 2),
            "the replacement writer reaches its first notice candidate and marker"
        );
        assert_eq!(
            after[8].3,
            (4, 4),
            "one notice candidate and marker per hold"
        );
        let (file, rest, ops, _) = &after[1];
        // The first hold claimed its notice durably, tried its post once and added its marker.
        let stored: serde_json::Value = serde_json::from_slice(&file.1).unwrap();
        assert_eq!(stored["items"][0]["queue_notice_claimed"], true, "{stored}");
        let posts = |rest: &[String]| rest.iter().filter(|r| r.starts_with("POST ")).count();
        assert_eq!(posts(rest), 1, "one failed notice post: {rest:?}");
        assert_eq!(ops.1, 1, "the first hold's one 📬 marker");
        // Re-judging that hold published no queue write, sent nothing and touched no reaction.
        let (file, rest, ops, _) = &after[2];
        for (look, later) in after[3..=5].iter().enumerate() {
            assert_eq!(later.0.0, file.0, "look {}: no publish", look + 2);
            assert_eq!(later.0.1, file.1, "look {}: same bytes", look + 2);
            assert_eq!(later.1, *rest, "look {}: no request", look + 2);
            assert_eq!(
                later.2,
                *ops,
                "look {}: no reaction op of any kind",
                look + 2
            );
        }
        // The failed post is never retried by a later hold either: the claim stays spent.
        assert_eq!(posts(&after[8].1), 1, "{:?}", after[8].1);
    }
}
