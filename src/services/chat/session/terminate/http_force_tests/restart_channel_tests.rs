use super::*;
use crate::domain::host_observation::EffortResume;
use crate::domain::ids::MessageId;
use crate::services::chat::actions::channel_restart::TERMINAL_SWITCH_REFUSED;
use crate::services::chat::actions::restart_hosted;
use crate::services::chat::actions::{SayProbe, restart_channel_probed_for_tests};
use crate::services::chat::actions::{
    clear_channel_session_state, probe_restart_seed_admitted_for_tests,
    probe_restart_seed_for_tests, restart_channel_for_tests, switch_mode_for_tests,
    switch_terminal_for_tests,
};
use crate::services::chat::ids;
use crate::services::chat::outbound::bot_http::test_outbound;
use crate::services::chat::outbound::channel::turn_io;
use crate::services::chat::previous_provider_session;
use crate::services::chat::queue::cancel_backstop_test_support as wake_probe;

use crate::services::chat::input::start::{
    install_root_recovery_launch, owner_drive_for_test, start_idle_for_test, wake_drive_for_test,
};
use crate::services::chat::queue::input_owner::drive::{self, Drive, Handoff};
use crate::services::chat::queue::input_owner::restart_gate;
use crate::services::chat::queue::input_owner::restart_seed::{Admitted, Seed, SeedStatus, Target};
use crate::services::chat::runtime_store::channel_prefs::{
    TerminalMove, begin_terminal_move, terminal_moves,
};
use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
use crate::services::session_host::terminal_switch::Switch;
use crate::services::session_host::thread_host::{
    begin_switch, end_switch, switch_resume, switching,
};
use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
use crate::services::turn_orchestrator::restart_operation::Operation;
use poise::serenity_prelude as serenity;

const SELECTOR: &str = "019ee441-173c-735c-9a24-812800000001";
const WAIT: Duration = Duration::from_secs(10);

fn data(node: &Node) -> crate::services::chat::Data {
    crate::services::chat::Data {
        shared: node.shared.clone(),
        token: "restart-common-fixture".into(),
        provider: node.shared.provider.clone(),
    }
}

async fn invoke(node: &Node, operation: u64) -> Vec<String> {
    invoke_command(node, operation, "!restart").await
}

async fn invoke_command(node: &Node, operation: u64, command: &'static str) -> Vec<String> {
    let http = Arc::new(serenity::Http::new(""));
    tokio::time::timeout(
        WAIT,
        restart_channel_for_tests(
            &http,
            &data(node),
            channel(),
            ("restart-fixture", command, operation),
        ),
    )
    .await
    .expect("the actual restart common entry completes")
    .unwrap()
}

async fn seed_selector(node: &Node) {
    sqlx::query(
        "UPDATE sessions SET claude_session_id=$2, raw_provider_session_id=$2 WHERE session_key=$1",
    )
    .bind(&node.key)
    .bind(SELECTOR)
    .execute(&node.pool)
    .await
    .unwrap();
}

async fn selectors(node: &Node) -> (Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE session_key=$1",
    )
    .bind(&node.key)
    .fetch_optional(&node.pool)
    .await
    .unwrap()
    .unwrap_or_default()
}

async fn install_owner(node: &Node) {
    assert_ne!(runtime_store::allocate_process_generation(), 0);
    let persistence = crate::services::chat::queue_persistence_context(
        &node.shared,
        &node.shared.provider,
        channel(),
    );
    node.shared
        .mailbox(channel())
        .v2_ensure_channel(&persistence, channel())
        .await
        .unwrap();
}

type WakeHook = Arc<dyn Fn() + Send + Sync>;
struct Wakes {
    previous: Option<WakeHook>,
    observations: Arc<Mutex<Vec<(bool, bool)>>>,
}

impl Wakes {
    fn observe(shared: &Arc<SharedData>) -> Self {
        let observations = Arc::new(Mutex::new(Vec::new()));
        let saved = observations.clone();
        let shared = shared.clone();
        let previous = wake_probe::set_owner_wake_for_tests(
            channel(),
            Some(Arc::new(move || {
                let free = shared
                    .session_transition_locks
                    .lock(channel())
                    .try_lock_owned()
                    .is_ok();
                let gated =
                    restart_gate::inflight(shared.provider.as_str(), &shared.token_hash, CHANNEL);
                saved.lock().unwrap().push((free, gated));
            })),
        );
        Self {
            previous,
            observations,
        }
    }

    async fn after_reopen(&self) {
        tokio::time::timeout(WAIT, async {
            loop {
                let reopened = self
                    .observations
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(free, gated)| *free && !gated);
                if reopened {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("an installed owner is woken after transition and restart gate reopen");
    }
}

impl Drop for Wakes {
    fn drop(&mut self) {
        wake_probe::set_owner_wake_for_tests(channel(), self.previous.take());
    }
}

const GREETING: &str = "안녕하세요. 세션 재시작 완료.";

async fn ended(node: &Node, rig: &hosted::P11TerminationRig, closes: usize, greeting: bool) {
    let effects = node.effects(rig).await;
    assert_eq!(effects.row, retired());
    assert_eq!(effects.session, disconnected());
    assert_eq!(effects.closes(), closes);
    assert_eq!(
        selectors(node).await,
        (Some(SELECTOR.into()), Some(SELECTOR.into()))
    );
    assert_eq!(
        effects.dispatches,
        dispatches("dispatched", "dispatched"),
        "these two dispatch rows are not the captured turn's dispatch"
    );
    if greeting {
        assert_eq!(
            items(node).await,
            [GREETING],
            "the owner holds the greeting"
        );
    }
}

async fn replace_with_unknown_successor(node: &Node) -> Value {
    let unknown = json!({"schema":9917,"state":"bound","successor":"new-incarnation"});
    sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE session_key=$1")
        .bind(&node.key)
        .bind(&unknown)
        .execute(&node.pool)
        .await
        .unwrap();
    unknown
}

async fn raw(node: &Node) -> Value {
    sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE session_key=$1")
        .bind(&node.key)
        .fetch_one(&node.pool)
        .await
        .unwrap()
}

async fn dispatch_state(node: &Node) -> Vec<(String, String, Option<i64>)> {
    sqlx::query_as("SELECT id, status, retry_count::BIGINT FROM task_dispatches ORDER BY id")
        .fetch_all(&node.pool)
        .await
        .unwrap()
}

#[test]
fn restart_common_retires_disconnects_keeps_selector_and_wakes_owner_pg() {
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::restart_common_retires_disconnects_keeps_selector_and_wakes_owner_pg",
    ) else {
        return;
    };
    runtime.block_on(async {
        let node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
        seed_selector(&node).await;
        install_owner(&node).await;
        node.start(51, "restart-common-turn").await;
        let (observed, pool, key, shared) = (
            ran(),
            node.pool.clone(),
            node.key.clone(),
            node.shared.clone(),
        );
        let seen = observed.clone();
        probe_before_postlude(Box::new(move || {
            Box::pin(async move {
                assert_eq!(
                    hosted::row(&pool, &key).await,
                    retired(),
                    "retirement precedes disconnect"
                );
                let selected: Option<String> = sqlx::query_scalar(
                    "SELECT raw_provider_session_id FROM sessions WHERE session_key=$1",
                )
                .bind(&key)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(selected.as_deref(), Some(SELECTOR));
                assert!(
                    shared
                        .session_transition_locks
                        .lock(channel())
                        .try_lock_owned()
                        .is_err()
                );
                seen.store(true, Ordering::SeqCst);
            })
        }));
        let wakes = Wakes::observe(&node.shared);
        let response = invoke_command(&node, 900_812_801, "/restart").await;
        assert!(
            response
                .last()
                .is_some_and(|text| text.contains("기존 세션 종료를 확인")),
            "{response:?}"
        );
        assert!(
            observed.load(Ordering::SeqCst),
            "the real termination postlude was observed"
        );
        ended(&node, &rig, 1, true).await;
        assert!(test_turn::active(&node.shared, channel()).await.is_none());
        wakes.after_reopen().await;
        drop(wakes);
        node.finish().await;
    });
}

type Cores = [FakeCore; 2];

fn terminal_child(
    name: &str,
    parent: Option<u64>,
) -> Option<(
    hosted::P11TerminationRig,
    Cores,
    tokio::runtime::Runtime,
    crate::config::TestRuntimeRootGuard,
)> {
    let (rig, _) = rig_child(name)?;
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let [hc, rex] = [HostKind::HerdrCore, HostKind::Rex].map(FakeCore::start);
    let relate = move || {
        if let Some(parent) = parent {
            std::mem::forget(force_relation_for_test(CHANNEL, Relation::Child { parent }));
        }
    };
    relate();
    let configured = parent.unwrap_or(CHANNEL).to_string();
    let at = (hosted::NODE, &*configured, &ProviderKind::Claude);
    let config = crate::services::session_host::registry::session_core_rig_tests::boot_config(
        at,
        HostKind::HerdrCore,
        &[&hc, &rex],
    );
    crate::services::provider_hosting::install_provider_hosting_config(&config);
    let (rig_threads, core_threads) = (rig.thread_installer(), hc.thread_installer(at, &[&rex]));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(move || {
            rig_threads();
            core_threads();
            relate();
        })
        .build()
        .unwrap();
    Some((rig, [hc, rex], runtime, root))
}

async fn terminal_node(
    rig: &hosted::P11TerminationRig,
    cores: &Cores,
    parent: Option<u64>,
) -> (Node, impl Drop) {
    let (node, hosts) = bound_hc_node(rig, cores, parent, 0).await;
    node.start(51, "terminal-turn").await;
    (node, hosts)
}

async fn bound_hc_node(
    rig: &hosted::P11TerminationRig,
    [hc, rex]: &Cores,
    parent: Option<u64>,
    generation: u64,
) -> (Node, impl Drop) {
    let bound = Some(hosted::HostedState::Bound);
    let node = Node::bind_booted(rig, bound, None, &ProviderKind::Claude, generation).await;
    seed_selector(&node).await;
    let row = (&*node.shared.token_hash, &*node.key);
    let mut record = rig.record_as(row, hosted::HostedState::Bound, "claude");
    let hosts = hc.take_over_stored(&node.pool, &mut record, &[rex]).await;
    if let Some(parent) = parent {
        let parent = parent.to_string();
        hc.thread_installer((hosted::NODE, &parent, &ProviderKind::Claude), &[rex])();
    }
    install_owner(&node).await;
    (node, hosts)
}

async fn clear_drops_the_moved_conversation(node: &Node) {
    let mut moved = TerminalMove {
        provider: String::new(),
        was_screen: false,
        host: "rex".into(),
        resume: Some(EffortResume {
            original: None,
            operation: "terminal-switch".into(),
            native_session: SELECTOR.into(),
            retired_nonce: hosted::EXECUTION.into(),
            required: true,
        }),
        mode: None,
    };
    begin_terminal_move(&node.pool, CHANNEL, &moved)
        .await
        .unwrap();
    begin_switch(CHANNEL, HostKind::Rex, moved.resume.take());
    let replies = text_clear(node).await;
    let kept = (switching(CHANNEL), switch_resume(CHANNEL));
    assert_eq!(kept, (Some(HostKind::Rex), None), "{replies:?}");
    let stored = terminal_moves(&node.pool).await.unwrap();
    assert_eq!(stored, [(CHANNEL, Ok(moved))]);
    assert!(
        matches!(replies.as_slice(), [reply] if reply.contains("대화 세션을 초기화했어요.")),
        "{replies:?}"
    );
    end_switch(CHANNEL, false);
}

type Handed = Arc<Mutex<Vec<(String, Option<HostKind>)>>>;

fn hand_waiting_inputs(node: &Node, engine_move: bool) -> (Handed, Option<WakeHook>) {
    let handed = Handed::default();
    let seen = handed.clone();
    let handoff: Handoff = Arc::new(move |front| {
        let at = (front.1.text.clone(), switching(CHANNEL));
        seen.lock().unwrap().push(at);
        if engine_move {
            end_switch(CHANNEL, false);
        }
        Box::pin(async { Err("this fixture starts no session".into()) })
    });
    let drive = Arc::new(Drive {
        shutdown: None,
        mailbox: node.shared.mailbox(channel()),
        channel: CHANNEL,
        handoff,
        settled: None,
        notice: None,
    });
    let token = node.shared.token_hash.clone();
    let wake = move || {
        if (!engine_move || switching(CHANNEL).is_some())
            && !restart_gate::inflight("claude", &token, CHANNEL)
        {
            drive::wake(drive.clone());
        }
    };
    let previous = wake_probe::set_owner_wake_for_tests(channel(), Some(Arc::new(wake)));
    (handed, previous)
}

#[test]
fn clear_in_a_thread_after_terminal_drops_the_moved_conversation_pg() {
    let parent = Some(CHANNEL - 1);
    let Some((rig, cores, runtime, _root)) = terminal_child(
        "restart_channel_tests::clear_in_a_thread_after_terminal_drops_the_moved_conversation_pg",
        parent,
    ) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = terminal_node(&rig, &cores, parent).await;
        let data = data(&node);
        let asked = switch_terminal_for_tests(&data, channel(), "rex", "900812821");
        let told = tokio::time::timeout(WAIT, asked).await.unwrap().unwrap();
        assert!(
            told[0].contains("진행 중인 답변은 여기서 멈춰요. 이미 나온 글은 남아요."),
            "{told:?}"
        );
        assert_eq!(switching(CHANNEL), Some(HostKind::Rex), "{told:?}");
        assert_eq!(hosted::row(&node.pool, &node.key).await, retired());
        clear_drops_the_moved_conversation(&node).await;
        node.finish().await;
    });
}

#[test]
fn clear_while_terminal_ends_the_old_session_is_done_before_a_waiting_input_is_handed_on_pg() {
    let Some((rig, cores, runtime, _root)) = terminal_child(
        "restart_channel_tests::clear_while_terminal_ends_the_old_session_is_done_before_a_waiting_input_is_handed_on_pg",
        None,
    ) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = terminal_node(&rig, &cores, None).await;
        waiting(&node).await;
        let (handed, previous) = hand_waiting_inputs(&node, true);
        let shared = node.shared.clone();
        let (asked, clearing) = tokio::sync::oneshot::channel();
        probe_restart_seed_admitted_for_tests(Box::new(move || {
            Box::pin(async move {
                let mut clear = Box::pin(async move {
                    let http = Arc::new(serenity::Http::new(""));
                    let provider = &ProviderKind::Claude;
                    clear_channel_session_state(
                        turn_io(&http),
                        &shared,
                        provider,
                        channel(),
                        "test",
                    )
                    .await
                });
                assert!(futures::poll!(clear.as_mut()).is_pending());
                assert!(asked.send(tokio::spawn(clear)).is_ok());
            })
        }));
        let data = data(&node);
        let switched = switch_terminal_for_tests(&data, channel(), "rex", "900812822");
        let told = tokio::time::timeout(WAIT, switched).await.unwrap().unwrap();
        let handed = handed.lock().unwrap().clone();
        assert!(handed.is_empty(), "{handed:?} {told:?}");
        let clear = clearing.await.unwrap();
        clear.await.unwrap().unwrap();
        let next = "다음 글부터 rex에서 이어 가요.";
        assert_eq!(told.last().map(String::as_str), Some(next), "{told:?}");
        assert_eq!(switching(CHANNEL), Some(HostKind::Rex));
        assert!(
            items(&node).await.is_empty(),
            "the clear discards the input"
        );
        wake_probe::set_owner_wake_for_tests(channel(), previous);
        end_switch(CHANNEL, false);
        node.finish().await;
    });
}

#[test]
fn terminal_ends_the_old_session_and_hands_a_waiting_input_on_without_a_greeting_pg() {
    let Some((rig, cores, runtime, _root)) = terminal_child(
        "restart_channel_tests::terminal_ends_the_old_session_and_hands_a_waiting_input_on_without_a_greeting_pg",
        None,
    ) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = terminal_node(&rig, &cores, None).await;
        let [hc, rex] = &cores;
        let live = || hc.world().sessions[0].live;
        let data = data(&node);
        let ask = |engine, id| switch_terminal_for_tests(&data, channel(), engine, id);

        let told = ask("hc", "900812811").await.unwrap();
        assert_eq!(
            told,
            [format!(
                "{TERMINAL_SWITCH_REFUSED} {}",
                Switch::already_running("hc")
            )]
        );
        assert!(live() && test_turn::active(&node.shared, channel()).await.is_some());

        let unsaved =
            "ALTER TABLE kv_meta ADD CONSTRAINT unsaved CHECK (key NOT LIKE '%terminal_move%')";
        sqlx::query(unsaved).execute(&node.pool).await.unwrap();
        let told = tokio::time::timeout(WAIT, ask("rex", "900812813")).await;
        assert!(live() && switching(CHANNEL).is_none(), "{told:?}");
        assert!(test_turn::active(&node.shared, channel()).await.is_some());
        let saved = "ALTER TABLE kv_meta DROP CONSTRAINT unsaved";
        sqlx::query(saved).execute(&node.pool).await.unwrap();

        waiting_id(&node, CHANNEL + 70).await;
        let cancel = node.shared.clone();
        probe_restart_seed_for_tests(Box::new(move || {
            Box::pin(async move {
                crate::services::chat::queue::mailbox_cancel_all_waiting(
                    &cancel,
                    &ProviderKind::Claude,
                    channel(),
                )
                .await;
            })
        }));
        let moved = async {
            while switching(CHANNEL) != Some(HostKind::Rex) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            assert!(!live(), "the channel moved before its old session ended");
        };
        let asked = async { tokio::join!(ask("rex", "900812812"), moved).0.unwrap() };
        let told = tokio::time::timeout(WAIT, asked)
            .await
            .expect("with nothing waiting the command answers at once");
        assert!(
            told[0].contains("진행 중인 답변은 여기서 멈춰요. 이미 나온 글은 남아요."),
            "{told:?}"
        );
        assert_eq!(
            told[1..],
            [
                "기존 세션 종료를 확인했어요.",
                "다음 글부터 rex에서 이어 가요."
            ]
        );
        assert_eq!(hosted::row(&node.pool, &node.key).await, retired());
        assert!(items(&node).await.is_empty(), "no greeting is queued");
        assert!(rex.world().sessions.is_empty());

        end_switch(CHANNEL, false);
        let (handed, previous) = hand_waiting_inputs(&node, true);
        waiting(&node).await;
        let told = tokio::time::timeout(WAIT, ask("rex", "900812814"))
            .await
            .expect("the waiting input settles the move")
            .unwrap();
        assert_eq!(
            told,
            [
                "기존 세션은 이미 끝나 있어요.",
                "⚠ rex 세션을 열지 못했어요. 다음 글은 hc에서 이어 가요."
            ]
        );
        let first = handed.lock().unwrap().first().cloned();
        assert_eq!(first, Some((WAITING.into(), Some(HostKind::Rex))));
        wake_probe::set_owner_wake_for_tests(channel(), previous);
        assert!(rig.writes().is_empty(), "{:?}", rig.writes());
        assert!(test_turn::active(&node.shared, channel()).await.is_none());

        clear_drops_the_moved_conversation(&node).await;
        node.finish().await;
    });
}

async fn waiting_ids(node: &Node) -> Vec<u64> {
    let mailbox = node.shared.mailbox(channel());
    let owner = mailbox.v2_request(|slot| slot.as_ref().ok_or("owner missing")?.json());
    let snapshot = owner.await.unwrap();
    (snapshot["items"].as_array().unwrap().iter())
        .map(|item| item["message_id"].as_u64().unwrap())
        .collect()
}

fn failed_open(node: &Node) -> crate::services::session_host::terminal_switch::Opener {
    let source = node.shared.clone();
    Box::new(move || {
        Box::pin(async move {
            use crate::services::chat::session_termination::restart_recovery::select;
            let selected = select(&source, &source.provider, channel()).await;
            crate::services::chat::official_range::abandon(
                source.pg_pool.as_ref().unwrap(),
                selected,
                CHANNEL,
            )
            .await;
            Err("this fixture opens no session".into())
        })
    })
}

#[test]
fn terminal_waits_for_first_input_and_keeps_both_waiting_messages_pg() {
    use crate::services::chat::finish::test_support::native_turn as native;
    use crate::services::hosted_launch::clear_epoch::Launching;
    let name =
        "restart_channel_tests::terminal_waits_for_first_input_and_keeps_both_waiting_messages_pg";
    let Some((rig, [hc, rex], runtime, root)) = terminal_child(name, None) else {
        return;
    };
    runtime.block_on(async {
        let state = hosted::HostedState::Bound;
        let node = Node::bind_booted(&rig, Some(state), None, &ProviderKind::Claude, 1).await;
        seed_selector(&node).await;
        let mut record = rig.record_as((&node.shared.token_hash, &node.key), state, "claude");
        let _hosts = hc.take_over_stored(&node.pool, &mut record, &[&rex]).await;
        let root = root.path().canonicalize().unwrap();
        let stored = StoredRuntime::at(&root);
        stored.attach(&node.shared);
        install_owner(&node).await;
        let opening = Launching::for_launch(&record.owner).unwrap();
        let path = root.join("opening.jsonl");
        std::fs::write(&path, []).unwrap();
        let target = native::target(&root, &record.owner.logical_key, hosted::EXECUTION);
        let source = native::R3Source {
            file: native::file_id(&path),
            origin: native::R3Source::origin(target, "claude".into(), "native".into(), path),
            offset: 0,
            binding_watermark: None,
        };
        let shared = &node.shared;
        shared
            .turn_view_reconciler
            .record_test_reactions(test_outbound(Arc::new(serenity::Http::new(""))));
        let (id, key) =
            native::reserve_receipt(shared, CHANNEL, CHANNEL + 1, &source, "first", true).await;
        node.start(CHANNEL + 1, &format!("episode-{CHANNEL}")).await;
        let inputs = [CHANNEL + 70, CHANNEL + 71];
        for id in inputs {
            waiting_id(&node, id).await;
        }
        let (handed, previous) = hand_waiting_inputs(&node, true);
        let data = data(&node);
        let ask = |engine, id| Box::pin(switch_terminal_for_tests(&data, channel(), engine, id));
        let mut older = ask("hc", "900812896");
        let mut asked = ask("rex", "900812897");
        assert!(futures::poll!(&mut older).is_pending());
        assert!(futures::poll!(&mut asked).is_pending());
        assert!(hc.world().sessions[0].live && handed.lock().unwrap().is_empty());
        native::r3_keyed(shared, CHANNEL, &id, &key).await;
        opening.scope_for_test().finish_start_for_test();
        let (cancelled, told) = tokio::time::timeout(WAIT, async { tokio::join!(older, asked) })
            .await
            .unwrap();
        assert!(cancelled.unwrap().iter().any(|line| line.contains("취소")));
        let told = told.unwrap();
        assert!(!hc.world().sessions[0].live, "{told:?}");
        assert_eq!(
            handed.lock().unwrap().first().cloned(),
            Some((WAITING.into(), Some(HostKind::Rex))),
            "{told:?}"
        );
        assert_eq!(waiting_ids(&node).await, inputs);
        wake_probe::set_owner_wake_for_tests(channel(), previous);
        node.finish().await;
    });
}

async fn hold_waiting_input(node: &Node) {
    waiting(node).await;
    let mailbox = node.shared.mailbox(channel());
    for attempt in 0..4 {
        if attempt > 0 {
            mailbox
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    owner.tick(owner.deadline_due().ok_or("retry due missing")?)
                })
                .await
                .unwrap();
        }
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                let front = owner.front().ok_or("no front")?;
                owner.grant_front(&front)?;
                Ok(front)
            })
            .await
            .unwrap();
        let claim = drive::claim_turn(&mailbox, front.1.message_id, &front)
            .await
            .unwrap()
            .unwrap();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .unwrap()
                    .retry_setup_claimed((&front, claim.number()), 0, None)
            })
            .await
            .unwrap();
    }
    assert!(holds_waiting_input(node).await);
}

async fn holds_waiting_input(node: &Node) -> bool {
    assert_eq!(items(node).await, [WAITING]);
    let mailbox = node.shared.mailbox(channel());
    let held = mailbox.v2_request(|slot| {
        let owner = slot.as_ref().unwrap();
        assert!(owner.deadline_due().is_none());
        Ok(owner.retry_waiting(&owner.front().unwrap()))
    });
    held.await.unwrap()
}

#[test]
fn only_a_finished_mode_switch_resumes_the_held_input_pg() {
    use crate::services::chat::runtime_store::channel_prefs::settle_move;
    let name = "restart_channel_tests::only_a_finished_mode_switch_resumes_the_held_input_pg";
    let Some((rig, cores, runtime, _root)) = terminal_child(name, None) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = terminal_node(&rig, &cores, None).await;
        hold_waiting_input(&node).await;
        let data = data(&node);
        let failed = switch_mode_for_tests(&data, channel(), "900812861", failed_open(&node));
        let told = tokio::time::timeout(WAIT, failed).await.unwrap().unwrap();
        assert!(told.last().unwrap().contains("열지 못했어요"), "{told:?}");
        assert!(holds_waiting_input(&node).await, "{told:?}");

        let pool = node.pool.clone();
        let open = Box::new(move || {
            Box::pin(async move {
                settle_move(&pool, CHANNEL, Some("herdr_core")).await?;
                Ok(false)
            }) as _
        });
        let switched = switch_mode_for_tests(&data, channel(), "900812862", open);
        let told = tokio::time::timeout(WAIT, switched).await.unwrap().unwrap();
        assert_eq!(told.last().unwrap(), "공식 통신 방식으로 바꿨어요.");
        assert!(!holds_waiting_input(&node).await, "{told:?}");
        node.finish().await;
    });
}

#[test]
fn only_a_started_terminal_switch_resumes_the_held_input_pg() {
    let name = "restart_channel_tests::only_a_started_terminal_switch_resumes_the_held_input_pg";
    let Some((rig, cores, runtime, _root)) = terminal_child(name, None) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = terminal_node(&rig, &cores, None).await;
        hold_waiting_input(&node).await;
        let data = data(&node);
        let ask = |id| switch_terminal_for_tests(&data, channel(), "rex", id);
        sqlx::query(
            "ALTER TABLE kv_meta ADD CONSTRAINT unsaved CHECK (key NOT LIKE '%terminal_move%')",
        )
        .execute(&node.pool)
        .await
        .unwrap();
        let told = tokio::time::timeout(WAIT, ask("900812863")).await;
        let told = told.unwrap().unwrap();
        assert!(switching(CHANNEL).is_none(), "{told:?}");
        assert!(holds_waiting_input(&node).await, "{told:?}");
        until("the refused switch's owner pass settles", async || {
            use crate::services::chat::queue::input_owner::drive::running_for_test;
            let told: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM message_outbox WHERE source='retained_input_notice'",
            )
            .fetch_one(&node.pool)
            .await
            .unwrap();
            told == 1 && !running_for_test(CHANNEL)
        })
        .await;

        sqlx::query("ALTER TABLE kv_meta DROP CONSTRAINT unsaved")
            .execute(&node.pool)
            .await
            .unwrap();
        let (handed, previous) = hand_waiting_inputs(&node, true);
        let told = tokio::time::timeout(WAIT, ask("900812864")).await;
        let told = told.unwrap().unwrap();
        assert!(!holds_waiting_input(&node).await, "{told:?}");
        assert_eq!(
            handed.lock().unwrap().first().cloned(),
            Some((WAITING.into(), Some(HostKind::Rex))),
            "{told:?}"
        );
        wake_probe::set_owner_wake_for_tests(channel(), previous);
        node.finish().await;
    });
}

#[test]
fn clear_and_an_overlapping_mode_change_explain_the_switch_in_progress() {
    use crate::services::chat::actions::{control::clear_audit::failure_reply, while_switching};
    let name = "restart_channel_tests::clear_and_an_overlapping_mode_change_explain_the_switch_in_progress";
    let Some((rig, cores, runtime, _root)) = terminal_child(name, None) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = terminal_node(&rig, &cores, None).await;
        let shared = &node.shared;
        let mut replies = Vec::new();
        while_switching(shared, channel(), async {
            let http = Arc::new(serenity::Http::new(""));
            let clear = clear_channel_session_state(
                turn_io(&http),
                shared,
                &shared.provider,
                channel(),
                "!clear",
            );
            replies.push(failure_reply(&clear.await.unwrap_err()));
            let data = data(&node);
            let change = switch_mode_for_tests(&data, channel(), "900812859", failed_open(&node));
            replies.extend(
                crate::test_support::wait::await_within(change, WAIT)
                    .await
                    .unwrap(),
            );
        })
        .await;
        let refusal = "세션 전환 중이에요. 전환이 끝난 뒤 다시 시도해 주세요.";
        assert_eq!(replies, [refusal, refusal]);
        node.finish().await;
    });
}

#[test]
fn mode_switch_after_retirement_pg() {
    use crate::services::chat::runtime_store::channel_prefs::settle_move;
    use crate::services::session_host::{
        surface_policy::mode, terminal_choice::Mode, terminal_switch::restore_mode,
    };

    const CASE: &str = "ADK_MODE_RETIREMENT_CASE";
    let Ok(case) = std::env::var(CASE) else {
        let mut failures = Vec::new();
        for case in [
            "claude-rex",
            "claude-hc",
            "codex-rex",
            "codex-hc",
            "idle",
            "child",
            "replay",
            "dispatch",
            "routine",
            "disconnect-error",
        ] {
            let home = tempfile::tempdir().unwrap();
            let test = concat!(module_path!(), "::mode_switch_after_retirement_pg");
            let output = hosted::child_command(test, CHANNEL, home.path())
                .env(CASE, case)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            if !output.status.success() || !stdout.contains("1 passed; 0 failed") {
                let stderr = String::from_utf8_lossy(&output.stderr);
                failures.push(format!("{case}: {stdout}\n{stderr}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        return;
    };
    let parent = (case == "dispatch").then_some(CHANNEL + 100);
    let name = "restart_channel_tests::mode_switch_after_retirement_pg";
    let (rig, [hc, rex], runtime, _root) = terminal_child(name, parent).unwrap();
    let provider = if case.starts_with("codex") {
        ProviderKind::Codex
    } else {
        ProviderKind::Claude
    };
    let (core, other) = if case.ends_with("rex") {
        (&rex, &hc)
    } else {
        (&hc, &rex)
    };
    let dispatch = (case == "dispatch").then_some(DISPATCH);
    let blocked = matches!(case.as_str(), "child" | "replay" | "dispatch");
    let run = async {
        let bound = hosted::HostedState::Bound;
        let node = Node::bind_booted(&rig, Some(bound), dispatch, &provider, 1).await;
        seed_selector(&node).await;
        let row = (&*node.shared.token_hash, &*node.key);
        let mut record = rig.record_as(row, bound, provider.as_str());
        let pool = &node.pool;
        let _hosts = core.take_over_stored(pool, &mut record, &[other]).await;
        {
            let session = &mut core.world().sessions[0];
            session.conversation = SELECTOR.into();
            session.resumes = match provider {
                ProviderKind::Claude => ["claude", "--resume"],
                _ => ["codex", "resume"],
            };
        }
        if let Some(parent) = parent {
            core.thread_installer((hosted::NODE, &parent.to_string(), &provider), &[other])();
        }
        install_owner(&node).await;
        let mut receipt = None;
        match case.as_str() {
            "child" => {
                sqlx::query("INSERT INTO sessions (session_key, provider, status, parent_session_id)
                        SELECT 'live-child', provider, 'turn_active', id FROM sessions WHERE session_key=$1")
                        .bind(&node.key).execute(pool).await.unwrap();
            }
            "replay" => {
                let held = crate::db::replay_disposition::tests::receipt_on(
                    pool,
                    &CHANNEL.to_string(),
                    provider.as_str(),
                    &["9090"],
                    "withheld",
                )
                .await
                .unwrap();
                sqlx::query(
                    "UPDATE sessions SET current_replay_receipt_id=$2 WHERE session_key=$1",
                )
                .bind(&node.key)
                .bind(held)
                .execute(pool)
                .await
                .unwrap();
                receipt = Some(held);
            }
            "dispatch" => {}
            "routine" => waiting_routine(&node).await,
            "disconnect-error" => {
                sqlx::raw_sql(
                    "CREATE FUNCTION refuse_disconnect() RETURNS trigger LANGUAGE plpgsql AS
                        $$ BEGIN RAISE EXCEPTION 'forced disconnect error'; END $$;
                     CREATE TRIGGER refuse_disconnect BEFORE UPDATE ON sessions FOR EACH ROW
                        WHEN (NEW.status='disconnected') EXECUTE FUNCTION refuse_disconnect()",
                )
                .execute(pool)
                .await
                .unwrap();
            }
            _ => {
                sqlx::query(
                    "UPDATE sessions SET status='idle', active_children=$2 WHERE session_key=$1",
                )
                .bind(&node.key)
                .bind(i32::from(case != "idle"))
                .execute(pool)
                .await
                .unwrap();
            }
        }
        restore_mode(pool, CHANNEL).await.unwrap();
        assert_eq!(mode(&provider, CHANNEL), Ok(Mode::Tui));
        let db = pool.clone();
        let host = core.kind();
        let open = Box::new(move || {
            Box::pin(async move {
                settle_move(&db, CHANNEL, Some(host.as_str())).await?;
                Ok(false)
            }) as _
        });
        let data = data(&node);
        let waiting = (case == "routine").then(|| hand_waiting_inputs(&node, false));
        let switch = switch_mode_for_tests(&data, channel(), "900812853", open);
        let told = tokio::time::timeout(WAIT, switch).await.unwrap().unwrap();
        assert!(!core.world().sessions[0].live, "{told:?}");
        assert_eq!(raw(&node).await["state"], "retired");
        assert!(terminal_moves(pool).await.unwrap().is_empty());
        if case == "disconnect-error" {
            assert_eq!(mode(&provider, CHANNEL), Ok(Mode::Tui), "{told:?}");
            let why = "모드를 바꾸지 않았어요. 세션 정리를 마치지 못했어요. 다음 글은 화면 모드에서 이어 가요.";
            assert_eq!(
                told.iter().filter(|line| *line == why).count(),
                1,
                "{told:?}"
            );
            assert_eq!(told.last().unwrap(), why);
            node.finish().await;
            return;
        }
        let state: (String, i32, Option<String>, Option<i64>) = sqlx::query_as(
            "SELECT status, active_children, active_dispatch_id, current_replay_receipt_id
                 FROM sessions WHERE session_key=$1",
        )
        .bind(&node.key)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(state.2.as_deref(), dispatch);
        assert_eq!(state.3, receipt);
        assert_eq!(mode(&provider, CHANNEL), Ok(Mode::Stream), "{told:?}");
        assert_eq!(told.last().unwrap(), "공식 통신 방식으로 바꿨어요.");
        if let Some((handed, previous)) = waiting {
            until("the waiting routine input goes on", async || {
                !handed.lock().unwrap().is_empty()
            })
            .await;
            assert_eq!(*handed.lock().unwrap(), [(WAITING.to_owned(), None)]);
            assert_eq!(waiting_ids(&node).await, [CHANNEL + 70]);
            wake_probe::set_owner_wake_for_tests(channel(), previous);
        }
        if blocked {
            assert_ne!(state.0, "disconnected");
            if case == "child" {
                let live: bool = sqlx::query_scalar(
                    "SELECT status='turn_active' AND closed_at IS NULL
                        FROM sessions WHERE session_key='live-child'",
                )
                .fetch_one(pool)
                .await
                .unwrap();
                assert!(live);
            }
        } else {
            assert_eq!((state.0.as_str(), state.1), ("disconnected", 0), "{told:?}");
            assert_eq!(selectors(&node).await.1.as_deref(), Some(SELECTOR));
        }
        node.finish().await;
    };
    let logs = crate::logging::tests::capture_logs_with_default_filter(|| runtime.block_on(run));
    let outcome = match case.as_str() {
        "disconnect-error" => "mode_cleanup_failed_next_tui",
        _ => "answered",
    };
    assert!(
        logs.lines()
            .any(|line| line.contains("discord_restart_triggered") && line.contains(outcome)),
        "{logs}"
    );
}

#[test]
fn switching_ai_keeps_the_running_command_then_closes_the_departed_terminal_pg() {
    use crate::db::agents::{channel_selection, insert_agent_channels_for_tests, update_channel};
    use crate::services::session_host::{
        surface_policy::mode, terminal_choice::Mode, terminal_switch::restore_mode,
    };
    use ProviderKind::{Claude, Codex};
    use std::os::unix::process::CommandExt;
    let name = "restart_channel_tests::switching_ai_keeps_the_running_command_then_closes_the_departed_terminal_pg";
    let Some((rig, [hc, rex], runtime, _root)) = terminal_child(name, None) else {
        return;
    };
    runtime.block_on(async {
        let bound = hosted::HostedState::Bound;
        let node = Node::bind_booted(&rig, Some(bound), None, &Codex, 1).await;
        seed_selector(&node).await;
        let row = (&*node.shared.token_hash, &*node.key);
        let mut record = rig.record_as(row, bound, "codex");
        let _hosts = hc.take_over_stored(&node.pool, &mut record, &[&rex]).await;
        {
            let session = &mut hc.world().sessions[0];
            session.conversation = SELECTOR.into();
            session.resumes = ["codex", "resume"];
        }
        install_owner(&node).await;
        node.sql(
            "UPDATE sessions SET status = $2 WHERE session_key = $1",
            Some("idle"),
        )
        .await;
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let id = CHANNEL.to_string();
        let mut config = crate::config::Config::default();
        config.agents = serde_json::from_value(json!([{
            "id":"switch", "name":"switch", "channels":{"claude":{"id":&id}}
        }]))
        .unwrap();
        config.discord.channel_ai_switch = vec!["switch".into()];
        crate::config_live_reload::install(config);
        insert_agent_channels_for_tests(&node.pool, "switch", Some(&id), None).await;
        let mut claude =
            crate::services::chat::host_teardown_fixture_test_host::shared_on(&node.pool).await;
        Arc::get_mut(&mut claude).unwrap().health_registry = Arc::downgrade(&node.registry);
        for shared in [&node.shared, &claude] {
            let _ = shared.http.cached_bot_token.set("test-token".into());
        }
        node.registry
            .register_standby("claude".into(), claude.clone())
            .await;
        let receiver = crate::services::tui_o::ownership::gate("claude");
        receiver.acquired();
        let previous = wake_probe::set_owner_wake_for_tests(channel(), Some(Arc::new(|| {})));
        restore_mode(&node.pool, CHANNEL).await.unwrap();
        assert_eq!(mode(&Codex, CHANNEL), Ok(Mode::Tui));
        let mut command = std::process::Command::new("sleep");
        command.arg("60");
        // SAFETY: setsid is async-signal-safe and the closure touches no shared state.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut command = command.spawn().unwrap();

        update_channel(&node.pool, CHANNEL, |state| {
            state["provider"] = "claude".into();
            state["previous"] = "codex".into();
        })
        .await
        .unwrap();
        let switched = tokio::time::timeout(WAIT, claude.transfer_waiting(channel())).await;
        switched.unwrap().unwrap();
        assert_eq!(
            channel_selection(&node.pool, CHANNEL).await.unwrap(),
            Some((Claude, None))
        );
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(hc.world().sessions[0].live);

        let pool = node.pool.clone();
        let (observed, recovery) = tokio::sync::oneshot::channel();
        probe_before_postlude(Box::new(move || {
            Box::pin(async move {
                use crate::services::session_host::terminal_choice::SwitchInProgress;
                use crate::services::session_host::terminal_switch::{
                    interrupted, restore_choices,
                };
                restore_choices(&pool).await.unwrap();
                let available = SwitchInProgress::check(CHANNEL).is_ok();
                let replay = interrupted(&pool, &Codex).await.unwrap();
                observed.send((available, replay.is_empty())).unwrap();
            })
        }));
        command.kill().unwrap();
        command.wait().unwrap();
        assert_eq!(
            tokio::time::timeout(WAIT, recovery).await.unwrap().unwrap(),
            (true, true),
            "recovery allows Claude mode changes without replaying Codex /tuimode"
        );
        tokio::time::timeout(WAIT, async {
            while hc.world().sessions[0].live
                || mode(&Codex, CHANNEL) != Ok(Mode::Stream)
                || !terminal_moves(&node.pool).await.unwrap().is_empty()
                || switching(CHANNEL).is_some()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the departed terminal closes once its command ends");
        assert_eq!(selectors(&node).await.1.as_deref(), Some(SELECTOR));
        receiver.close();
        wake_probe::set_owner_wake_for_tests(channel(), previous);
        node.finish().await;
    });
}

#[test]
fn switch_interrupts_answer_and_keeps_two_waiting_inputs() {
    use crate::services::session_host::terminal_choice::{Mode, switch_mode};
    let Some((rig, cores, runtime, _root)) = terminal_child(
        "restart_channel_tests::switch_interrupts_answer_and_keeps_two_waiting_inputs",
        None,
    ) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = terminal_node(&rig, &cores, None).await;
        let inputs = [CHANNEL + 70, CHANNEL + 71];
        for id in inputs {
            waiting_id(&node, id).await;
        }
        assert_eq!(waiting_ids(&node).await, inputs);
        let (handed, previous) = hand_waiting_inputs(&node, false);
        let (opening, opened) = tokio::sync::oneshot::channel();
        let early = handed.clone();
        let fail = failed_open(&node);
        let open = Box::new(move || {
            let handed = early.lock().unwrap().len();
            let _ = opening.send((switch_mode(CHANNEL), handed));
            fail()
        });
        let shared = node.shared.clone();
        let (asked, clearing) = tokio::sync::oneshot::channel();
        probe_restart_seed_admitted_for_tests(Box::new(move || {
            Box::pin(async move {
                let clear = async move {
                    let http = Arc::new(serenity::Http::new(""));
                    let provider = &ProviderKind::Claude;
                    let cleared = clear_channel_session_state(
                        turn_io(&http),
                        &shared,
                        provider,
                        channel(),
                        "test",
                    );
                    cleared.await.map(drop).map_err(|why| why.to_string())
                };
                let clear = futures::FutureExt::shared(Box::pin(clear));
                let _ = futures::poll!(clear.clone());
                tokio::spawn(clear.clone());
                assert!(asked.send(clear).is_ok());
            })
        }));
        let data = data(&node);
        let switched = switch_mode_for_tests(&data, channel(), "900812851", open);
        let told = tokio::time::timeout(WAIT, switched).await.unwrap().unwrap();
        assert_eq!(
            told[0],
            "진행 중인 답변은 여기서 멈춰요. 이미 나온 글은 남아요."
        );
        assert!(
            told.iter().any(|line| line.contains("열지 못했어요")),
            "{told:?}"
        );
        assert_eq!(switch_mode(CHANNEL), None);
        assert!(terminal_moves(&node.pool).await.unwrap().is_empty());
        let opened = opened.await.unwrap();
        assert_eq!(opened, (Some(Mode::Stream), 0), "{told:?}");
        assert!(!cores[0].world().sessions[0].live);
        assert!(test_turn::active(&node.shared, channel()).await.is_none());
        assert_eq!(hosted::row(&node.pool, &node.key).await, retired());
        let refused = clearing.await.unwrap().await;
        assert_eq!(waiting_ids(&node).await, inputs, "{refused:?}");
        let refused = refused.unwrap_err();
        assert!(refused.contains("전환 중"), "{refused}");
        until("the first waiting input goes on", async || {
            !handed.lock().unwrap().is_empty()
        })
        .await;
        let first = (WAITING.to_owned(), None);
        assert_eq!(*handed.lock().unwrap(), [first]);
        assert_eq!(waiting_ids(&node).await, inputs);
        assert!(rig.writes().is_empty(), "{:?}", rig.writes());
        wake_probe::set_owner_wake_for_tests(channel(), previous);
        let at = (Some(&node.pool), &data.provider, CHANNEL);
        crate::services::session_host::terminal_switch::Switch::admit_mode(
            at,
            (Mode::Stream, false),
            None,
            Box::new(|| Box::pin(async { Ok(false) })),
        )
        .await
        .unwrap();
        node.finish().await;
    });
}

#[test]
fn the_interrupted_screen_leaves_both_followups_to_the_official_session() {
    use crate::services::chat::runtime_store::channel_prefs::settle_move;
    use crate::services::session_host::{
        hosted_turn_launch::tests::finishing_answer, surface_policy::mode, terminal_choice::Mode,
    };
    let name = "restart_channel_tests::the_interrupted_screen_leaves_both_followups_to_the_official_session";
    let Some((rig, cores, runtime, _root)) = terminal_child(name, None) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = terminal_node(&rig, &cores, None).await;
        let wakes = Wakes::observe(&node.shared);
        let pool = node.pool.clone();
        let finish = finishing_answer(
            pool.clone(),
            serde_json::from_value(raw(&node).await).unwrap(),
        );
        let selected = || mode(&ProviderKind::Claude, CHANNEL).unwrap();
        let open = Box::new(move || {
            Box::pin(async move {
                tokio::task::spawn_blocking(finish).await.unwrap();
                if selected() == Mode::Stream {
                    settle_move(&pool, CHANNEL, Some("herdr_core")).await?;
                }
                Ok(false)
            }) as _
        });
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (resume, queued) = tokio::sync::oneshot::channel();
        probe_restart_seed_for_tests(Box::new(move || {
            Box::pin(async move {
                stop.send(()).unwrap();
                queued.await.unwrap();
            })
        }));
        let inputs = [CHANNEL + 70, CHANNEL + 71];
        let arrive = async {
            stopped.await.unwrap();
            for id in inputs {
                waiting_id(&node, id).await;
            }
            owner_pass(&node).await;
            assert_eq!(waiting_ids(&node).await, inputs);
            resume.send(()).unwrap();
        };
        let data = data(&node);
        let switch = switch_mode_for_tests(&data, channel(), "900812852", open);
        let run = async { tokio::join!(switch, arrive).0.unwrap() };
        let told = tokio::time::timeout(WAIT, run).await.unwrap();
        assert_eq!(
            told[0],
            "진행 중인 답변은 여기서 멈춰요. 이미 나온 글은 남아요."
        );
        assert_eq!(told.last().unwrap(), "공식 통신 방식으로 바꿨어요.");
        wakes.after_reopen().await;
        let received = Arc::new(Mutex::new(Vec::new()));
        let replies = received.clone();
        let mailbox = node.shared.mailbox(channel());
        owner_pass_with(
            &node,
            Arc::new(move |front| {
                let (mailbox, replies) = (mailbox.clone(), replies.clone());
                Box::pin(async move {
                    let id = front.1.message_id;
                    let claim = drive::claim_turn(&mailbox, id, &front).await?.unwrap();
                    replies.lock().unwrap().push((id, selected()));
                    mailbox
                        .v2_request(move |slot| {
                            slot.as_mut()
                                .unwrap()
                                .hand_off_claimed((&front, claim.number()), 0)
                                .map_err(String::from)
                        })
                        .await?;
                    Ok(())
                })
            }),
        )
        .await;
        assert_eq!(
            *received.lock().unwrap(),
            inputs.map(|id| (id, Mode::Stream))
        );
        assert!(waiting_ids(&node).await.is_empty());
        use crate::services::session_host::terminal_switch::Switch;
        let at = (Some(&node.pool), &data.provider, CHANNEL);
        for _ in 0..2 {
            let change = Switch::admit_mode(at, (Mode::Tui, false), None, failed_open(&node))
                .await
                .unwrap();
            let outcome = change.outcome.clone();
            change.begin(None).await.unwrap().settle(true).await;
            assert!(outcome.response().await.unwrap().contains("열지 못했어요"));
            assert_eq!(selected(), Mode::Stream);
            assert!(terminal_moves(&node.pool).await.unwrap().is_empty());
        }
        node.finish().await;
    });
}

#[test]
fn restart_common_cancelled_request_still_caches_its_completed_operation_pg() {
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::restart_common_cancelled_request_still_caches_its_completed_operation_pg",
    ) else {
        return;
    };
    runtime.block_on(async {
        let node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
        seed_selector(&node).await;
        install_owner(&node).await;
        let wakes = Wakes::observe(&node.shared);
        let (arrived, paused) = tokio::sync::oneshot::channel();
        let (resume, released) = tokio::sync::oneshot::channel();
        let (pool, key) = (node.pool.clone(), node.key.clone());
        probe_before_postlude(Box::new(move || Box::pin(async move {
            assert_eq!(hosted::row(&pool, &key).await, retired(), "this barrier follows the real close and retirement");
            arrived.send(()).unwrap();
            tokio::time::timeout(WAIT, released).await.expect("the retired postlude is released").unwrap();
        })));
        let data = data(&node);
        let http = Arc::new(serenity::Http::new(""));
        let request = tokio::spawn(async move {
            restart_channel_for_tests(&http, &data, channel(), ("restart-fixture", "!restart", 900_812_805)).await
        });
        tokio::time::timeout(WAIT, paused).await.expect("the actual close retired before its postlude").unwrap();
        assert_eq!(node.effects(&rig).await.closes(), 1);
        request.abort();
        assert!(tokio::time::timeout(WAIT, request).await.unwrap().unwrap_err().is_cancelled());
        resume.send(()).expect("the operation outlives its cancelled request");
        wakes.after_reopen().await;
        ended(&node, &rig, 1, true).await;
        let writes = rig.writes();
        let unknown = replace_with_unknown_successor(&node).await;
        let retry = invoke(&node, 900_812_805).await;
        assert!(retry.last().is_some_and(|text| text.contains("기존 세션 종료를 확인")),
            "request cancellation cannot replace the completed outcome with an unreadable-row refusal: {retry:?}");
        assert_eq!(rig.writes(), writes);
        assert_eq!(raw(&node).await, unknown);
        drop(wakes);
        node.finish().await;
    });
}

#[test]
fn restart_common_full_queue_still_terminates_and_preserves_waiting_originals_pg() {
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::restart_common_full_queue_still_terminates_and_preserves_waiting_originals_pg",
    ) else {
        return;
    };
    runtime.block_on(async {
        use crate::services::chat::queue::input_owner::admission::{
            Admission, AdmissionTicket, admit,
        };
        use crate::services::turn_orchestrator::{MAX_INTERVENTIONS_PER_CHANNEL, PendingQueueItem};

        let generation = runtime_store::allocate_process_generation();
        assert_ne!(generation, 0);
        let node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
        seed_selector(&node).await;
        install_owner(&node).await;
        let wakes = Wakes::observe(&node.shared);
        let mailbox = node.shared.mailbox(channel());
        let candidate = |index: usize| -> PendingQueueItem {
            let id = CHANNEL + u64::try_from(index).unwrap() + 1;
            serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":CHANNEL,
                "queued_generation":generation,"source_message_ids":[id],
                "has_reply_boundary":true,"merge_consecutive":false,
                "text":format!("full original {index}\n_ raw bytes + voice")}))
            .unwrap()
        };
        for index in 0..MAX_INTERVENTIONS_PER_CHANNEL {
            assert!(
                matches!(
                    admit(&mailbox, &candidate(index), AdmissionTicket::new()).await,
                    Admission::Accepted(_)
                ),
                "each original must actually enter durable custody"
            );
        }
        let overflow = candidate(MAX_INTERVENTIONS_PER_CHANNEL);
        assert!(
            matches!(admit(&mailbox, &overflow, AdmissionTicket::new()).await,
            Admission::Rejected(reason) if reason == "Full"),
            "Full is a real admission refusal"
        );
        let before = mailbox
            .v2_request(|slot| slot.as_ref().ok_or("owner missing")?.json())
            .await
            .unwrap();
        assert_eq!(
            before["items"].as_array().unwrap().len(),
            MAX_INTERVENTIONS_PER_CHANNEL
        );
        let before_bytes = serde_json::to_vec(&before["items"]).unwrap();
        let before_order: Vec<_> = before["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["message_id"].as_u64().unwrap())
            .collect();
        let persistence = crate::services::chat::queue_persistence_context(
            &node.shared,
            &ProviderKind::Claude,
            channel(),
        );
        let (path, _) =
            crate::services::turn_orchestrator::v2_queue(&persistence, channel()).unwrap();
        let disk_before: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            serde_json::to_vec(&disk_before["items"]).unwrap(),
            before_bytes
        );
        wakes.observations.lock().unwrap().clear();

        let response = invoke(&node, 900_812_807).await;
        let effects = node.effects(&rig).await;
        assert_eq!(
            effects.closes(),
            1,
            "a full queue cannot veto exact termination"
        );
        assert_eq!(effects.row, retired());
        assert_eq!(effects.session, disconnected());
        assert_eq!(
            selectors(&node).await,
            (Some(SELECTOR.into()), Some(SELECTOR.into()))
        );
        assert!(
            response
                .last()
                .is_some_and(|text| text.contains("기존 세션 종료를 확인")),
            "{response:?}"
        );
        wakes.after_reopen().await;
        let after = mailbox
            .v2_request(|slot| slot.as_ref().ok_or("owner missing")?.json())
            .await
            .unwrap();
        let waiting = |snapshot: &Value| {
            let items = snapshot["items"].as_array().unwrap();
            assert_eq!(items[0]["text"], GREETING, "the greeting runs first");
            Value::Array(items[1..].to_vec())
        };
        assert_eq!(
            serde_json::to_vec(&waiting(&after)).unwrap(),
            before_bytes,
            "restart preserves every waiting original byte and its order"
        );
        let after_order: Vec<_> = after["items"]
            .as_array()
            .unwrap()
            .iter()
            .skip(1)
            .map(|item| item["message_id"].as_u64().unwrap())
            .collect();
        assert_eq!(after_order, before_order);
        let disk_after: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            serde_json::to_vec(&waiting(&disk_after)).unwrap(),
            before_bytes
        );
        assert!(
            response
                .last()
                .is_some_and(|text| text.contains("인사말을 대기열에 등록")),
            "{response:?}"
        );
        assert!(
            matches!(admit(&mailbox, &overflow, AdmissionTicket::new()).await,
            Admission::Rejected(reason) if reason == "Full"),
            "custody stays Full after restart"
        );
        node.finish().await;
        drop(wakes);
    });
}

async fn prior_of(node: &Node, id: u64) -> Result<SeedStatus, String> {
    Seed::prior(&node.shared.mailbox(channel()), &operation(node, id)).await
}

fn operation(node: &Node, id: u64) -> Operation {
    let provider = node.shared.provider.as_str();
    Operation::new(provider, &node.shared.token_hash, CHANNEL, &id.to_string()).unwrap()
}

async fn items(node: &Node) -> Vec<String> {
    queued_texts(&node.shared.mailbox(channel())).await
}

async fn queued_texts(
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
) -> Vec<String> {
    let snapshot = mailbox
        .v2_request(|slot| slot.as_ref().ok_or("owner missing")?.json())
        .await
        .unwrap();
    (snapshot["items"].as_array().unwrap().iter())
        .map(|item| item["text"].as_str().unwrap().to_string())
        .collect()
}

async fn retained(node: &Node) -> Vec<(String, String)> {
    let snapshot = node
        .shared
        .mailbox(channel())
        .v2_request(|slot| slot.as_ref().ok_or("owner missing")?.json())
        .await
        .unwrap();
    (snapshot["retained_inputs"].as_array().unwrap().iter())
        .map(|kept| {
            (
                kept["input"]["original"]["text"].as_str().unwrap().into(),
                kept["reason"].to_string(),
            )
        })
        .collect()
}

const WAITING: &str = "waiting original\n_ raw bytes";

async fn waiting(node: &Node) {
    waiting_id(node, CHANNEL + 71).await;
}

fn waiting_item(id: u64) -> crate::services::turn_orchestrator::PendingQueueItem {
    let generation = runtime_store::process_generation();
    serde_json::from_value(json!({"author_id":7,"message_id":id,
        "channel_id":CHANNEL,"queued_generation":generation,
        "source_message_ids":[id],"has_reply_boundary":true,
        "merge_consecutive":false,"text":WAITING}))
    .unwrap()
}

async fn waiting_routine(node: &Node) {
    let context = json!({"origin":"headless",
        "source":crate::domain::agent_handoff::ROUTINE_SOURCE,
        "metadata":{"human_input":{"origin_id":"routine"}}});
    let mailbox = node.shared.mailbox(channel());
    let item = waiting_item(CHANNEL + 70);
    let admitted = mailbox.v2_admit_ticket_with_context(item, "routine".into(), context);
    admitted.await.unwrap();
}

async fn waiting_id(node: &Node, id: u64) {
    use crate::services::chat::queue::input_owner::admission::{Admission, AdmissionTicket, admit};
    let original = waiting_item(id);
    let mailbox = node.shared.mailbox(channel());
    let admitted = admit(&mailbox, &original, AdmissionTicket::new());
    assert!(matches!(admitted.await, Admission::Accepted(_)));
}

async fn crashed_after_commit(node: &Node, id: u64) {
    crashed_after_commit_owning(node, id, None).await;
}

async fn crashed_after_commit_owning(node: &Node, id: u64, dispatch: Option<&str>) {
    let mailbox = node.shared.mailbox(channel());
    let mut seed = Seed::of(&mailbox, &operation(node, id)).await.unwrap();
    let against = Target {
        nonce: Some(hosted::EXECUTION),
        dispatch,
    };
    let admitted = seed.admit(&mailbox, ("!restart", "restart-fixture"), against);
    assert!(matches!(admitted.await, Admitted::Created));
    assert_eq!(items(node).await, [GREETING]);
}

async fn gateway(node: &Node) -> impl Sized + use<> {
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    let (proxy, gateway, server) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let context = crate::services::chat::test_fixtures::serenity_context(proxy, gateway).await;
    crate::services::chat::ready_gateway_for_test(&node.shared, context);
    server
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let waited = tokio::time::timeout(WAIT, async {
        while !done().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    waited.await.unwrap_or_else(|_| panic!("{what}"));
}

#[test]
fn restart_common_commits_the_greeting_before_the_close_and_answers_a_replay_from_its_ticket_pg() {
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::restart_common_commits_the_greeting_before_the_close_and_answers_a_replay_from_its_ticket_pg",
    ) else {
        return;
    };
    runtime.block_on(async {
        let node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
        seed_selector(&node).await;
        install_owner(&node).await;
        waiting(&node).await;
        node.start(51, "restart-greeting-turn").await;
        let (observed, mailbox, shared) =
            (ran(), node.shared.mailbox(channel()), node.shared.clone());
        let seen = observed.clone();
        probe_before_postlude(Box::new(move || {
            Box::pin(async move {
                assert_eq!(
                    queued_texts(&mailbox).await,
                    [GREETING, WAITING],
                    "the greeting was committed, ahead of waiting input, before the close"
                );
                assert!(restart_gate::inflight(
                    "claude",
                    &shared.token_hash,
                    CHANNEL
                ));
                seen.store(true, Ordering::SeqCst);
            })
        }));
        let wakes = Wakes::observe(&node.shared);
        let response = invoke(&node, 900_812_811).await;
        let last = response.last().unwrap();
        assert!(
            last.contains("기존 세션 종료를 확인") && last.contains("인사말을 대기열에 등록"),
            "{response:?}"
        );
        assert!(
            !last.contains("인사말을 시작했어요."),
            "admission is never reported as a started greeting: {response:?}"
        );
        assert!(observed.load(Ordering::SeqCst));
        let effects = node.effects(&rig).await;
        assert_eq!((effects.closes(), effects.row.clone()), (1, retired()));
        assert_eq!(effects.session, disconnected());
        assert_eq!(items(&node).await, [GREETING, WAITING]);
        wakes.after_reopen().await;

        restart_gate::forget_for_tests(&operation(&node, 900_812_811));
        let writes = rig.writes();
        let replay = invoke(&node, 900_812_811).await;
        let last = replay.last().unwrap();
        assert!(
            last.contains("이미 처리한 다시 시작 요청") && last.contains("인사말을 대기열에 등록"),
            "{replay:?}"
        );
        assert_eq!(rig.writes(), writes, "a replayed operation closes nothing");
        assert_eq!(
            items(&node).await,
            [GREETING, WAITING],
            "and queues nothing"
        );
        drop(wakes);
        node.finish().await;
    });
}

#[test]
fn restart_common_failed_close_answers_first_then_withdraws_its_greeting_pg() {
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::restart_common_failed_close_answers_first_then_withdraws_its_greeting_pg",
    ) else {
        return;
    };
    runtime.block_on(async {
        let node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
        seed_selector(&node).await;
        install_owner(&node).await;
        waiting(&node).await;
        rig.core.world().refuse_destroy = true;
        let initial_closes = node.effects(&rig).await.closes();
        let wakes = Wakes::observe(&node.shared);
        let said = Arc::new(Mutex::new(Vec::new()));
        let (seen, mailbox) = (said.clone(), node.shared.mailbox(channel()));
        let probe: SayProbe = Arc::new(move |text| {
            let (seen, mailbox) = (seen.clone(), mailbox.clone());
            Box::pin(async move {
                let queued = queued_texts(&mailbox).await;
                seen.lock().unwrap().push((text, queued));
            })
        });
        let http = Arc::new(serenity::Http::new(""));
        let identity = ("restart-fixture", "!restart", 900_812_812);
        let fixture = data(&node);
        let call = restart_channel_probed_for_tests(&http, &fixture, channel(), identity, probe);
        let replies = tokio::time::timeout(WAIT, call).await.unwrap().unwrap();
        let last = replies.last().unwrap();
        assert!(
            !last.contains("종료를 확인했어요") && !last.contains("대기열에 등록"),
            "a failed close is never reported as a restart: {replies:?}"
        );
        let said = said.lock().unwrap().clone();
        assert_eq!(
            said.last().map(|(_, queued)| queued.clone()),
            Some(vec![GREETING.to_string(), WAITING.to_string()]),
            "the failure is said while the greeting is still queued: {said:?}"
        );
        wakes.after_reopen().await;
        assert_eq!(items(&node).await, [WAITING], "the greeting is withdrawn");
        assert!(retained(&node).await.is_empty());
        assert_eq!(
            Seed::prior(
                &node.shared.mailbox(channel()),
                &operation(&node, 900_812_812)
            )
            .await,
            Ok(SeedStatus::Gone)
        );
        assert_eq!(
            hosted::row(&node.pool, &node.key).await,
            Some((hosted::HostedState::Bound, hosted::EXECUTION.into())),
            "the old session is kept"
        );
        assert_eq!(
            selectors(&node).await,
            (Some(SELECTOR.into()), Some(SELECTOR.into()))
        );
        assert_eq!(node.effects(&rig).await.closes(), initial_closes + 1);
        drop(wakes);
        node.finish().await;
    });
}

#[test]
fn restart_seed_left_before_the_close_is_refused_at_boot_and_never_reaches_the_live_session_pg() {
    let Some((rig, runtime)) = rig_child_with(
        "restart_channel_tests::restart_seed_left_before_the_close_is_refused_at_boot_and_never_reaches_the_live_session_pg",
        true,
    ) else {
        return;
    };
    runtime.block_on(async {
        let node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
        seed_selector(&node).await;
        node.sql("UPDATE sessions SET status='idle', active_dispatch_id=NULL, last_heartbeat=NULL WHERE session_key=$1 AND $2::TEXT IS NULL", None).await;
        install_owner(&node).await;
        crashed_after_commit(&node, 900_812_815).await;
        let _gateway = gateway(&node).await;
        let (launched, _launch) = observe_restart_launch();
        wake_drive_for_test(&node.shared, channel());
        let prior = || prior_of(&node, 900_812_815);
        until("the boot drive settles the greeting", async || {
            prior().await != Ok(SeedStatus::Queued) || launched.load(Ordering::SeqCst)
        })
        .await;
        assert!(
            !launched.load(Ordering::SeqCst),
            "a greeting queued against a live execution is never launched"
        );
        assert_eq!(prior().await, Ok(SeedStatus::Retained));
        let kept = retained(&node).await;
        assert!(
            matches!(kept.as_slice(), [(text, reason)]
                if text == GREETING && reason.contains("restart greeting refused")),
            "the refusal is the owner's visible start failure: {kept:?}"
        );
        assert!(items(&node).await.is_empty());
        assert!(rig.writes().is_empty(), "the permit sends no close");
        assert_eq!(
            hosted::row(&node.pool, &node.key).await,
            Some((hosted::HostedState::Bound, hosted::EXECUTION.into()))
        );
        node.finish().await;
    });
}

async fn text_clear(node: &Node) -> Vec<String> {
    use crate::services::chat::actions::ClearCommand;
    use crate::services::chat::admin_host_guard::tests::Recorder;
    use crate::services::chat::outbound::channel::turn_io;
    use crate::services::chat::terminal::relay_e2e::discord_mock;

    let api = Recorder::start().await;
    let (_, gateway, server) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let context =
        discord_mock::serenity_context(format!("http://127.0.0.1:{}", api.port), gateway).await;
    crate::services::chat::ready_gateway_for_test(&node.shared, context.clone());
    let message = MessageId::new(CHANNEL + 2);
    let (io, data) = (turn_io(&context.http), data(node));
    let cleared =
        ClearCommand::Text(message.get()).clear_all(&io, &data, channel(), 1.into(), false);
    let report = tokio::time::timeout(WAIT, cleared).await.unwrap().unwrap();
    let posted = format!("POST /api/v10/channels/{CHANNEL}/messages ");
    let posts = api.take().into_iter().filter_map(|call| {
        let body: Value = serde_json::from_str(call.strip_prefix(&posted)?).ok()?;
        Some(body["content"].as_str()?.to_owned())
    });
    let replies = posts.chain([report.excluding(message).reply()]).collect();
    server.abort();
    replies
}

async fn owner_pass(node: &Node) {
    let shared = node.shared.clone();
    let idle: Handoff = Arc::new(move |front| {
        let shared = shared.clone();
        Box::pin(async move { start_idle_for_test(shared, channel(), front).await })
    });
    owner_pass_with(node, idle).await;
}

async fn owner_pass_with(node: &Node, idle: Handoff) {
    let mut drive = owner_drive_for_test(
        (node.shared.mailbox(channel()), Some(node.pool.clone())),
        (node.shared.provider.clone(), CHANNEL),
        idle,
        Some(node.shared.clone()),
    );
    let previous = Arc::get_mut(&mut drive).unwrap().settled.take();
    let completed = ran();
    let observed = completed.clone();
    Arc::get_mut(&mut drive).unwrap().settled = Some(Arc::new(move || {
        let (previous, observed) = (previous.clone(), observed.clone());
        Box::pin(async move {
            if let Some(previous) = previous {
                previous().await;
            }
            observed.store(true, Ordering::SeqCst);
        })
    }));
    drive::wake(drive);
    until("the actual owner pass settles", async || {
        completed.load(Ordering::SeqCst)
    })
    .await;
}

async fn no_successor(node: &Node, rig: &hosted::P11TerminationRig) {
    let live: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions WHERE discord_token_hash=$1 AND channel_id=$2 AND hosted_execution->>'state' IN ('pending', 'bound')",
    ).bind(&node.shared.token_hash).bind(CHANNEL.to_string()).fetch_one(&node.pool).await.unwrap();
    assert_eq!(
        live, 0,
        "the overtaken restart installs no Pending or Bound successor"
    );
    assert_eq!(
        rig.core.world().sessions.len(),
        1,
        "the overtaken restart creates no successor"
    );
    assert_eq!(
        selectors(node).await,
        (None, None),
        "clear's deleted selectors stay deleted"
    );
}

async fn clear_before_seed(
    rig: &hosted::P11TerminationRig,
    vacant: bool,
    fault: Option<crate::services::chat::runtime_store::durable_probe::Step>,
) {
    use crate::services::chat::runtime_store::durable_probe::{Plan, Step, Watch};
    let node = Node::bind(rig, hosted::HostedState::Retired, None).await;
    seed_selector(&node).await;
    node.sql("UPDATE sessions SET status='idle', active_dispatch_id=NULL, last_heartbeat=NULL WHERE session_key=$1 AND $2::TEXT IS NULL", None).await;
    if vacant {
        node.sql(
            "DELETE FROM sessions WHERE session_key=$1 AND $2::TEXT IS NULL",
            None,
        )
        .await;
    }
    rig.end();
    crate::services::chat::host_defer_gate::tests::map_channel(&node.shared, channel(), "e07")
        .await;
    install_owner(&node).await;
    let wakes = Wakes::observe(&node.shared);
    let launches = Arc::new(AtomicUsize::new(0));
    let observed = launches.clone();
    let _launch = install_root_recovery_launch(
        channel(),
        Box::new(move |owner, _| {
            observed.fetch_add(1, Ordering::SeqCst);
            owner.defer_before_submit("fixture_stop");
            Err("NotSent(\"fixture_stop\")".into())
        }),
    );
    let (arrived, paused) = tokio::sync::oneshot::channel();
    let (resume, released) = tokio::sync::oneshot::channel();
    probe_restart_seed_for_tests(Box::new(move || {
        Box::pin(async move {
            arrived.send(()).unwrap();
            tokio::time::timeout(WAIT, released)
                .await
                .expect("seed admission is released")
                .unwrap();
        })
    }));
    let watch = Arc::new(Mutex::new(None::<Watch>));
    if let Some(step) = fault {
        let saved = watch.clone();
        let persistence = crate::services::chat::queue_persistence_context(
            &node.shared,
            &ProviderKind::Claude,
            channel(),
        );
        let (path, _) =
            crate::services::turn_orchestrator::v2_queue(&persistence, channel()).unwrap();
        probe_restart_seed_admitted_for_tests(Box::new(move || {
            Box::pin(async move {
                *saved.lock().unwrap() = Some(Watch::new(
                    &path,
                    Plan {
                        fail: vec![step],
                        ..Default::default()
                    },
                ));
            })
        }));
    }
    let operation_id = match (vacant, fault) {
        (true, _) => 900_812_824,
        (false, Some(Step::CreateTemp)) => 900_812_825,
        (false, Some(_)) => 900_812_826,
        (false, None) => 900_812_823,
    };
    let data = data(&node);
    let request = tokio::spawn(async move {
        let http = Arc::new(serenity::Http::new(""));
        restart_channel_for_tests(
            &http,
            &data,
            channel(),
            ("restart-fixture", "/restart", operation_id),
        )
        .await
    });
    tokio::time::timeout(WAIT, paused)
        .await
        .expect("restart pauses before seed admission")
        .unwrap();
    assert_eq!(prior_of(&node, operation_id).await, Ok(SeedStatus::Absent));
    assert!(restart_gate::inflight(
        "claude",
        &node.shared.token_hash,
        CHANNEL
    ));
    let replies = text_clear(&node).await;
    assert!(
        matches!(replies.as_slice(), [reply] if reply.contains("대화 세션을 초기화했어요.") && !reply.contains("대기 중인 글")),
        "{replies:?}"
    );
    assert_eq!(
        selectors(&node).await,
        (None, None),
        "the actual clear finishes before seed admission"
    );
    resume.send(()).unwrap();
    if let Some(step) = fault {
        until(
            &format!("withdrawal hits the injected {step:?} publication failure"),
            async || {
                request.is_finished()
                    || watch.lock().unwrap().as_ref().is_some_and(|watch| {
                        watch
                            .events()
                            .iter()
                            .any(|event| event.step == step && !event.ok)
                    })
            },
        )
        .await;
        let failures: Vec<_> = watch
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .events()
            .into_iter()
            .map(|event| (event.step, event.ok, event.target))
            .collect();
        assert!(
            failures.iter().any(|(at, ok, _)| *at == step && !ok),
            "{step:?}: publication failure ran before request completion: {failures:?}"
        );
        assert!(
            restart_gate::inflight("claude", &node.shared.token_hash, CHANNEL),
            "failed withdrawal keeps the restart gate closed"
        );
        assert!(
            !request.is_finished(),
            "an unconfirmed withdrawal is not reported as a completed restart"
        );
        assert_eq!(prior_of(&node, operation_id).await, Ok(SeedStatus::Queued));
        assert_eq!(
            items(&node).await,
            [GREETING],
            "the failure was not silently discarded in memory"
        );
        owner_pass(&node).await;
        assert_eq!(
            launches.load(Ordering::SeqCst),
            0,
            "the held seed never reaches a launch"
        );
        no_successor(&node, rig).await;
        drop(watch.lock().unwrap().take());
    }
    let response = tokio::time::timeout(WAIT, request)
        .await
        .expect("restart settles after clear")
        .unwrap()
        .unwrap();
    assert!(
        response
            .last()
            .is_some_and(|text| text.contains("겹친 세션 초기화 요청")),
        "clear cancels this restart: {response:?}"
    );
    assert!(
        response
            .iter()
            .all(|text| !text.contains("새 세션으로 시작해요")
                && !text.contains("인사말을 대기열에 등록")
                && !text.contains(&restart_hosted::greeting(SeedStatus::Settled))),
        "no successful restart is reported: {response:?}"
    );
    wakes.after_reopen().await;
    assert_eq!(
        prior_of(&node, operation_id).await,
        Ok(SeedStatus::Gone),
        "the admitted greeting is durably withdrawn before gate release"
    );
    assert!(
        items(&node).await.is_empty(),
        "clear leaves no greeting to run"
    );
    owner_pass(&node).await;
    assert_eq!(
        launches.load(Ordering::SeqCst),
        0,
        "a real owner pass reaches no launch"
    );
    no_successor(&node, rig).await;
    drop(wakes);
    node.finish().await;
}

#[test]
fn restart_common_retired_clear_before_seed_admission_leaves_no_successor_pg() {
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::restart_common_retired_clear_before_seed_admission_leaves_no_successor_pg",
    ) else {
        return;
    };
    crate::services::platform::shell::with_hostname_for_test(hosted::NODE, || {
        runtime.block_on(clear_before_seed(&rig, false, None));
    });
}

#[test]
fn restart_common_clear_keeps_the_gate_until_seed_withdrawal_is_confirmed_pg() {
    use crate::services::chat::runtime_store::durable_probe::Step;
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::restart_common_clear_keeps_the_gate_until_seed_withdrawal_is_confirmed_pg",
    ) else {
        return;
    };
    crate::services::platform::shell::with_hostname_for_test(hosted::NODE, || {
        for fault in [Step::CreateTemp, Step::ParentSync] {
            runtime.block_on(clear_before_seed(&rig, false, Some(fault)));
        }
    });
}

#[test]
fn restart_seed_left_after_the_retirement_detaches_its_captured_dispatch_at_boot_pg() {
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::restart_seed_left_after_the_retirement_detaches_its_captured_dispatch_at_boot_pg",
    ) else {
        return;
    };
    runtime.block_on(async {
        let node = Node::bind(&rig, hosted::HostedState::Retired, Some(DISPATCH)).await;
        seed_selector(&node).await;
        rig.end();
        install_owner(&node).await;
        crashed_after_commit_owning(&node, 900_812_821, Some(DISPATCH)).await;
        let before = dispatch_state(&node).await;
        let _gateway = gateway(&node).await;
        let (launched, _launch) = observe_restart_launch();
        wake_drive_for_test(&node.shared, channel());
        until("the drive settles the greeting", async || {
            prior_of(&node, 900_812_821).await != Ok(SeedStatus::Queued)
                || launched.load(Ordering::SeqCst)
        })
        .await;
        assert!(
            launched.load(Ordering::SeqCst),
            "the permit lets the greeting through: {:?}",
            retained(&node).await
        );
        let effects = node.effects(&rig).await;
        assert_eq!(
            effects.session,
            disconnected(),
            "detached before the launch"
        );
        assert_eq!(effects.row, retired());
        assert_eq!(effects.closes(), 0);
        assert_eq!(dispatch_state(&node).await, before);
        assert_eq!(
            selectors(&node).await,
            (Some(SELECTOR.into()), Some(SELECTOR.into()))
        );
        node.finish().await;
    });
}

#[test]
fn restart_seed_never_joins_a_live_execution_it_was_not_queued_against_pg() {
    let Some((rig, runtime)) = rig_child_with(
        "restart_channel_tests::restart_seed_never_joins_a_live_execution_it_was_not_queued_against_pg",
        true,
    ) else {
        return;
    };
    runtime.block_on(async {
        let node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
        node.sql("UPDATE sessions SET status='idle', active_dispatch_id=NULL, last_heartbeat=NULL WHERE session_key=$1 AND $2::TEXT IS NULL", None).await;
        install_owner(&node).await;
        let mailbox = node.shared.mailbox(channel());
        let mut seed = Seed::of(&mailbox, &operation(&node, 900_812_819)).await.unwrap();
        let against = Target {
            nonce: Some("an-execution-that-is-gone"),
            dispatch: None,
        };
        let admitted = seed.admit(&mailbox, ("!restart", "restart-fixture"), against);
        assert!(matches!(admitted.await, Admitted::Created));
        let _gateway = gateway(&node).await;
        let (launched, _launch) = observe_restart_launch();
        wake_drive_for_test(&node.shared, channel());
        until("the drive settles the greeting", async || {
            prior_of(&node, 900_812_819).await != Ok(SeedStatus::Queued)
                || launched.load(Ordering::SeqCst)
        })
        .await;
        assert!(!launched.load(Ordering::SeqCst));
        assert_eq!(prior_of(&node, 900_812_819).await, Ok(SeedStatus::Retained));
        assert!(rig.writes().is_empty());
        assert_eq!(
            hosted::row(&node.pool, &node.key).await,
            Some((hosted::HostedState::Bound, hosted::EXECUTION.into()))
        );
        node.finish().await;
    });
}

#[test]
fn restart_seed_reaches_the_hosted_launch_through_the_headless_start_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::hosted_admission::{Admission, force_for_test as force_admission};
    use crate::services::hosted_launch::{force_writer_accepts, o_store_for_test};
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::restart_seed_reaches_the_hosted_launch_through_the_headless_start_pg",
    ) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    runtime.block_on(async {
        let node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
        seed_selector(&node).await;
        node.sql("UPDATE sessions SET status='idle', active_dispatch_id=NULL, last_heartbeat=NULL WHERE session_key=$1 AND $2::TEXT IS NULL", None).await;
        rig.end();
        install_owner(&node).await;
        crashed_after_commit(&node, 900_812_822).await;
        let workdir = tempfile::tempdir().unwrap();
        let cli = workdir.path().join("claude");
        std::fs::write(&cli, "#!/bin/sh\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _cli = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CLAUDE_PATH",
            &cli,
        );
        crate::services::chat::host_defer_gate::tests::map_channel(&node.shared, channel(), "e07")
            .await;
        {
            let mut core = node.shared.core.lock().await;
            let session = core.sessions.get_mut(&channel()).unwrap();
            session.current_path = Some(workdir.path().display().to_string());
        }
        let root = crate::config::runtime_root().unwrap();
        let _open = force_admission(Admission::new(true, Some(root.join("no-stop-file"))));
        let (store, era) = o_store_for_test(&root, &[CHANNEL]);
        let mut seeded = store.open_channel(&era, CHANNEL).unwrap().unwrap();
        seeded.set_binding_checkpoint(3).unwrap();
        let _owned = crate::services::tui_o::cutover::test_override::force_channels(&[(
            CHANNEL, ClaudeTui,
        )]).with_screen();
        let _writer = force_writer_accepts(Some(true));
        let _gateway = gateway(&node).await;
        let _endpoint = crate::services::claude_tui::hook_server::publish_hook_endpoint(
            "http://127.0.0.1:9".into(),
        );
        wake_drive_for_test(&node.shared, channel());
        let successor = async || {
            let row = hosted::row(&node.pool, &node.key).await;
            row.filter(|(_, nonce)| nonce != hosted::EXECUTION)
        };
        until("the greeting's turn installs its successor or ends visibly", async || {
            successor().await.is_some() || prior_of(&node, 900_812_822).await == Ok(SeedStatus::Retained)
        })
        .await;
        let launched = successor().await;
        assert!(
            matches!(&launched, Some((hosted::HostedState::Pending | hosted::HostedState::Bound, _))),
            "the greeting reached the Hosted launch: row {launched:?}, retained {:?}",
            retained(&node).await
        );
        node.finish().await;
    });
}

#[test]
fn resume_closes_hosted_and_pins_the_exact_previous_or_named_source_pg() {
    use crate::services::session_resume::{ResumePreviousOptions, perform_resume_rebind};
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::resume_closes_hosted_and_pins_the_exact_previous_or_named_source_pg",
    ) else {
        return;
    };
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let simulated_home = root.path().join("operator-resume-home");
    let profile = "fixture-resume-agent";
    let home = simulated_home.join(".adk/profiles/claude").join(profile);
    let default_home = simulated_home.join(".claude");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&default_home).unwrap();
    let home = home.canonicalize().unwrap();
    let set_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let fake_home_env = set_env("HOME", &simulated_home.canonicalize().unwrap());
    let home_env = set_env("CLAUDE_CONFIG_DIR", &default_home);
    let parent = ChannelId::new(CHANNEL + 1);
    let parent_name = "resume-fixture-parent";
    let org = crate::services::chat::runtime_store::org_schema_path().unwrap();
    std::fs::create_dir_all(org.parent().unwrap()).unwrap();
    std::fs::write(
        org,
        serde_json::to_vec(&json!({
            "version": 1,
            "agents": {"resume-agent": {"display_name": "Resume Agent", "provider": "claude", "auth_profile": profile}},
            "channels": {"by_name": {"enabled": true, "mappings": {(parent_name): {"agent": "resume-agent"}}}},
            "provider_auth_profiles": {(profile): {"provider": "claude", "home": home}},
            "provider_auth_fallbacks": {"claude": {"enabled": true, "priority": ["default"]}},
        })).unwrap(),
    ).unwrap();
    let cli = root.path().join("claude-fixture");
    std::fs::write(&cli, "#!/bin/sh\nprintf '[]\\n'\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cli_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CLAUDE_PATH",
        &cli,
    );
    runtime.block_on(async {
        use crate::db::dispatched_sessions::hosted_execution::{
            self, HostedLookup, HostedLookupKey, HostedRecord, resume_plan,
        };
        use crate::services::tui_prompt_dedupe::{binding_context, binding_events as events};
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::MetadataExt;
        use crate::services::chat::terminal::relay_e2e::discord_mock;
        let node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
        assert!(node.shared.core.lock().await.sessions.is_empty());
        let mock = discord_mock::DiscordMockState::new();
        mock.add_thread(CHANNEL, parent.get());
        mock.name_channel(parent.get(), parent_name);
        let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
        let context = crate::services::chat::test_fixtures::serenity_context(proxy, gateway).await;
        crate::services::chat::ready_gateway_for_test(&node.shared, context);
        let logical = node.key.rsplit_once(':').unwrap().1;
        let held_opts = ResumePreviousOptions::default();
        let blocked = perform_resume_rebind(
            &node.pool, crate::services::chat::status::resume_ports(Some(&node.registry)),
            &node.key, Some(ProviderKind::Claude), Some(channel()), logical, &held_opts,
        ).await;
        assert!(matches!(blocked, Err(crate::services::session_resume::ResumeRebindError::ActiveTurn)));
        assert_eq!(node.effects(&rig).await.closes(), 0);
        let held = crate::services::claude::hosted_turn::release_hold(hosted::EXECUTION);
        assert!(matches!(held, crate::services::claude::hosted_turn::HoldRelease::Released));
        install_owner(&node).await;
        let current = root.path().join("lane-20261214-102001");
        let prior = root.path().join("lane-20261214-101959");
        for cwd in [&current, &prior] {
            std::fs::create_dir_all(cwd).unwrap();
        }
        let current = current.canonicalize().unwrap();
        let prior = prior.canonicalize().unwrap();
        let previous_sid = "019ee441-173c-735c-9a24-812800000002";
        let HostedLookup::Found(observed) = hosted_execution::load_hosted_execution_pg(
            &node.pool, HostedLookupKey::SessionKey(&node.key),
        ).await else {panic!("the fixture's hosted execution must exist")};
        let row_id = observed.session_id();
        let HostedRecord::Known(record) = observed.record else {panic!("known fixture row")};
        let logical = &record.owner.logical_key;
        let projects = home.join("projects");
        let context = binding_context::context_path("claude", hosted::EXECUTION).unwrap();
        std::fs::create_dir_all(context.parent().unwrap()).unwrap();
        let now = chrono::Utc::now();
        std::fs::write(&context, serde_json::to_vec(&binding_context::BindingContext {
            schema: 1, provider: "claude".into(), created_at: now, execution_nonce: hosted::EXECUTION.into(),
            tmux_session: logical.clone(), channel_id: Some(CHANNEL), owner_runtime_root: record.owner.runtime_root.clone(),
            host: Some(record.owner.owner_node.clone()), expected_native_session_id: Some(SELECTOR.into()), launch_mode: "fresh".into(),
            provider_root: Some(projects.clone()), first_prompt_digest: None, source_policy: None, resume_start: None,
        }).unwrap()).unwrap();
        let spool = root.path().join("o_store").join(CHANNEL.to_string()).join("cursor");
        std::fs::create_dir_all(&spool).unwrap();
        let bindings = root.path().join(events::BINDING_EVENTS_DIR);
        std::fs::create_dir_all(&bindings).unwrap();
        let mut log = String::new();
        for (seq, sid, cwd) in [(1, previous_sid, &prior), (2, SELECTOR, &current)] {
            let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
                cwd, sid, Some(&home),
            ).unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let bytes = format!("{}\n", json!({"type":"user","sessionId":sid,"cwd":cwd}));
            std::fs::write(&path, &bytes).unwrap();
            std::fs::File::open(&path).unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(3 * 86_400)).unwrap();
            let meta = std::fs::metadata(&path).unwrap();
            let source = events::SourceId {
                session_id: sid.into(), path, dev: meta.dev(), ino: meta.ino(),
            };
            let cursor = crate::services::tui_o::store::spool::Cursor {
                source: source.clone(), captured_through: bytes.len() as u64,
                prefix_hash: hex::encode(Sha256::digest(bytes)), retired: seq == 1, transition_cleanup: None,
            };
            std::fs::write(spool.join(format!("{seq}.json")),serde_json::to_vec(&cursor).unwrap()).unwrap();
            log.push_str(&format!("{}\n", serde_json::to_string(&events::BindingEvent {
                seq, channel_id: CHANNEL, provider: "claude".into(), tmux_session: logical.clone(),
                execution_nonce: Some(hosted::EXECUTION.into()), old: None,
                new: events::BindingTarget::Source(source),
                cause: events::BindingCause::Resume, parent_hint: None,
                evidence: events::BindingEvidence {hook_event: Some("session-start".into()), received_at: now},
                committed_at: now,
            }).unwrap()));
        }
        std::fs::write(bindings.join(format!("{CHANNEL}.log")),log).unwrap();
        sqlx::query("INSERT INTO hosted_resume_attempt_auth VALUES ($1, $2, $3, $4, $5)")
            .bind(row_id).bind(hosted::EXECUTION).bind(SELECTOR).bind(profile)
            .bind(projects.to_str().unwrap()).execute(&node.pool).await.unwrap();
        sqlx::query("UPDATE sessions SET cwd=$2, claude_session_id=$3, raw_provider_session_id=$3 WHERE id=$1")
            .bind(row_id).bind(current.to_str().unwrap()).bind(SELECTOR).execute(&node.pool).await.unwrap();

        let invoke = |opts| perform_resume_rebind(
            &node.pool, crate::services::chat::status::resume_ports(Some(&node.registry)),
            &node.key, Some(ProviderKind::Claude), Some(channel()), logical, opts,
        );
        let opts = ResumePreviousOptions::default();
        mock.fail_channel(CHANNEL);
        assert!(matches!(
            tokio::time::timeout(WAIT, invoke(&opts)).await.unwrap(),
            Err(crate::services::session_resume::ResumeRebindError::HostUnsupported(detail))
                if detail.contains("스레드의 부모 채널을 확인하지 못했어요")
        ));
        assert!(mock.failed_channel_reads() > 0);
        assert_eq!(node.effects(&rig).await.closes(), 0);
        mock.heal_channel(CHANNEL);

        let alias = root.path().join("lane/20261214-102001");
        std::fs::create_dir_all(&alias).unwrap();
        let alias = alias.canonicalize().unwrap();
        let transcript = |cwd: &std::path::Path| {
            crate::services::claude_tui::transcript_tail::claude_transcript_path(
                cwd, SELECTOR, Some(&home),
            ).unwrap()
        };
        assert_eq!(transcript(&alias), transcript(&current));
        let wrong = ResumePreviousOptions {
            session_id: Some(SELECTOR.into()),
            cwd: Some(alias.to_str().unwrap().into()),
        };
        assert!(matches!(
            tokio::time::timeout(WAIT, invoke(&wrong)).await.unwrap(),
            Err(crate::services::session_resume::ResumeRebindError::TargetTranscriptMissing(_))
        ));
        assert_eq!(node.effects(&rig).await.closes(), 0);

        let archive = crate::services::chat::test_fixtures::archive_tests::ArchiveMock::start_from(CHANNEL, parent.get(), parent_name).await;
        let archive_rest = adk_chat::services::chat::state::test_rest::install(archive.discord.http.clone());
        let previous = tokio::time::timeout(WAIT, invoke(&opts))
            .await.expect("resume must not wait on its own transition lock").unwrap();
        archive.archived_once().await;
        drop(archive_rest);
        assert!(previous.auto_selected);
        assert_eq!(previous.target_session_id, previous_sid);
        assert_eq!(previous.target_cwd, prior.to_str().unwrap());
        assert_eq!(node.effects(&rig).await.closes(), 1);
        let HostedLookup::Found(retired) = hosted_execution::load_hosted_execution_pg(
            &node.pool, HostedLookupKey::SessionKey(&node.key),
        ).await else {panic!("known retired row")};
        let pin = resume_plan::load_operator_target_pg(&node.pool, &retired).await.unwrap().unwrap();
        assert_eq!(pin.target.source.session_id, previous_sid);
        assert_eq!(pin.target.cwd, prior.to_str().unwrap());
        assert_eq!(pin.target.profile, profile);
        assert_eq!(pin.target.provider_root, projects);
        let launched_overlay = crate::services::platform::with_provider_execution_context(
            crate::services::provider_cli::ProviderExecutionContext {
                provider: "claude".into(),
                agent_id: Some("resume-agent".into()),
                channel_id: Some(CHANNEL.to_string()),
                ..Default::default()
            },
            || crate::services::chat::org_schema::overlay_from_tmux_session(ProviderKind::Claude, logical),
        ).unwrap();
        assert_eq!(launched_overlay.profile_id, pin.target.profile);
        assert_eq!(
            crate::services::claude::hosted_turn::handoff::operator_claude_root(&launched_overlay),
            Some(pin.target.provider_root.clone()),
        );
        assert_eq!(
            crate::services::chat::resume_launch_state_for_tests(&node.shared, channel()).await,
            Some((Some(previous_sid.into()), prior.to_str().unwrap().into())),
        );
        assert_eq!(items(&node).await, Vec::<String>::new());

        let named_opts = ResumePreviousOptions {session_id: Some(SELECTOR.into()), cwd: Some(current.to_str().unwrap().into())};
        let named = tokio::time::timeout(WAIT, invoke(&named_opts)).await.unwrap().unwrap();
        assert!(!named.auto_selected);
        assert_eq!(named.target_session_id, SELECTOR);
        assert_eq!(named.target_cwd, current.to_str().unwrap());
        assert_eq!(node.effects(&rig).await.closes(), 1);
        let transition = node.shared.session_transition_locks.acquire(channel()).await.unwrap();
        let (mut session, mut memento, mut reason) = (Some(SELECTOR.to_owned()), true, "resume");
        let restarted_fresh = previous_provider_session::expire_before_resume(
            &node.shared,
            &ProviderKind::Claude,
            channel(),
            previous_provider_session::ExpiryTarget {
                cutoff: None,
                notice: &mut false,
                mode: crate::services::turn_host::ExecutionMode::Interactive,
                cwd: &named.target_cwd,
                key: Some(&node.key),
                logical: Some(logical),
                transition: &transition,
                current: None,
            },
            (&mut session, &mut memento, &mut reason),
        )
        .await;
        assert_eq!(restarted_fresh, Ok(false), "a picked three-day-old conversation keeps its session");
        assert_eq!(session.as_deref(), Some(SELECTOR));
        drop(transition);
        assert!(mock.unhandled.lock().unwrap().is_empty());
        server.abort();
        node.finish().await;
    });
    drop((cli_env, home_env, fake_home_env));
}

#[test]
fn resume_rebinds_the_running_agy_conversation_and_worktree_pg() {
    resume_agy_channel(
        "restart_channel_tests::resume_rebinds_the_running_agy_conversation_and_worktree_pg",
        false,
    );
}

#[test]
fn resume_restores_an_agy_channel_without_a_screen_record_pg() {
    resume_agy_channel(
        "restart_channel_tests::resume_restores_an_agy_channel_without_a_screen_record_pg",
        true,
    );
}

fn resume_agy_channel(test: &str, unhosted: bool) {
    use crate::services::agy_acp::relay::{
        Action, Controller, Direction, Relay, launch::RelayLaunch,
    };
    use crate::services::chat::agy_delivery;
    use crate::services::session_resume::{ResumePreviousOptions, perform_resume_rebind};
    let Some((rig, runtime)) = rig_child(test) else {
        return;
    };
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let home = root.path().join("agy-home");
    let profile = home.join(".gemini");
    std::fs::create_dir_all(&profile).unwrap();
    let home_env =
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home);
    runtime.block_on(async {
        let provider = ProviderKind::Antigravity;
        let node = Node::bind_for(&rig, Some(hosted::HostedState::Bound), None, &provider).await;
        crate::services::claude::hosted_turn::release_hold(hosted::EXECUTION);
        let state = hosted::HostedState::Bound;
        let mut record = rig.record_as((&node.shared.token_hash, &node.key), state, provider.as_str());
        let own = root.path().join("own");
        let rotated = root.path().join("rotated");
        for cwd in [&own, &rotated] {
            std::fs::create_dir(cwd).unwrap();
        }
        let agent = crate::services::agy_acp::lifecycle_tests::fake_launch(&own, "uuid");
        let launch = RelayLaunch::prepare(
            &std::path::Path::new(&record.owner.runtime_root).join("ar"),
            crate::services::agy_acp::plan::RecordedStdio {
                logical_channel: CHANNEL, core: Some(crate::services::agy_acp::plan::RelayCore { endpoint: crate::services::turn_host::recorded_endpoint_for_test(CHANNEL, CHANNEL).unwrap(), witness: Some(crate::services::session_host::ServerWitness::for_test(1)) }),
                owner: record.owner.clone(),
                identity: crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
                execution_nonce: hosted::EXECUTION.parse().unwrap(),},
            &agent,
            "fixture".into(),
            std::path::Path::new("/bin/false"),
        )
        .unwrap();
        let relay = Relay::create(launch.dir(), launch.header().clone()).unwrap();
        let child = tokio::process::Command::new(&agent.program)
            .args(&agent.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let host = rig.core.shared_world();
        let running = tokio::spawn(async move {
            let ended = relay.run(child).await;
            host.lock().unwrap().sessions[0].end(Some(0));
            ended
        });
        let mut controller = Controller::attach(launch.dir(), launch.header()).await.unwrap();
        for (id, method) in [(1, "initialize"), (2, "session/new")] {
            let cause = controller.intent(json!({"kind": method})).await.unwrap().start;
            let mut raw = serde_json::to_vec(
                &json!({"jsonrpc":"2.0","id":id,"method":method,"params":{}}),
            )
            .unwrap();
            raw.push(b'\n');
            controller
                .accept(Action {
                    key: method.into(), cause, members: Vec::new(),
                    direction: Direction::Request, rpc_id: Some(id.into()), raw,
                })
                .await
                .unwrap();
        }
        record.source_ref.initial_source = launch.cancel_source();
        until("the agy conversation is recorded", async || {
            agy_delivery::recorded_conversation(&record).is_some()
        })
        .await;
        let logical = node.key.rsplit_once(':').unwrap().1;
        let resume = async |options: ResumePreviousOptions| {
            perform_resume_rebind(
                &node.pool, crate::services::chat::status::resume_ports(Some(&node.registry)),
                &node.key, Some(provider.clone()), Some(channel()), logical, &options,
            )
            .await
        };
        let (own, conversation) = (own.to_str().unwrap(), "7c9e6679-7425-40de-944b-e07fc1f90ae7");
        if unhosted {
            record.state = hosted::HostedState::Retired;
            (record.location, record.expected) = (None, None);
        }
        sqlx::query("UPDATE sessions SET cwd = $2, hosted_execution = $3 WHERE session_key = $1")
            .bind(&node.key)
            .bind(rotated.to_str().unwrap())
            .bind(sqlx::types::Json(&record))
            .execute(&node.pool)
            .await
            .unwrap();

        let [past, taken, elsewhere, expired] = [
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
            "33333333-3333-4333-8333-333333333333",
            "44444444-4444-4444-8444-444444444444",
        ];
        std::os::unix::fs::symlink(root.path(), root.path().join("alias")).unwrap();
        let alias = root.path().join("alias/own");
        let folder = std::path::Path::new(own);
        let transcripts = [
            (past, vec![alias.as_path(), folder], 3),
            (taken, vec![folder], 3),
            (elsewhere, vec![rotated.as_path()], 3),
            (expired, vec![folder], 8),
        ]
        .map(|(id, cwds, days)| {
            let path = crate::services::agy_acp::session_files::record_conversation_for_tests(
                &profile, id, &cwds, "앞 대화",
            );
            let modified = std::time::SystemTime::now() - Duration::from_secs(days * 86_400);
            std::fs::File::open(&path).unwrap().set_modified(modified).unwrap();
            path
        });
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, claude_session_id)
             VALUES ('fixture:other-agy-channel', 'antigravity', 'idle', $1)",
        )
        .bind(taken)
        .execute(&node.pool)
        .await
        .unwrap();
        let offered = crate::services::chat::actions::session_choices(
            &node.shared, &provider, channel(), "", std::time::Instant::now() + WAIT,
        )
        .await;
        assert_eq!(
            offered,
            Some(vec![
                ("기록된 대화 · own".into(), conversation.to_string()),
                ("앞 대화 · 3일 전 · own".into(), past.to_string()),
            ]),
        );
        for refused in ["01234567-1234-4123-8123-0123456789ab", elsewhere] {
            let picked = ResumePreviousOptions { session_id: Some(refused.into()), cwd: None };
            assert!(resume(picked).await.is_err(), "{refused}");
        }
        let resumed = resume(ResumePreviousOptions::default()).await.unwrap();
        assert_eq!((resumed.target_cwd.as_str(), resumed.target_session_id.as_str()), (own, conversation));
        let cwd: String = sqlx::query_scalar("SELECT cwd FROM sessions WHERE session_key = $1")
            .bind(&node.key)
            .fetch_one(&node.pool)
            .await
            .unwrap();
        assert_eq!(cwd, own);
        assert_eq!(
            agy_delivery::recorded_resume_selector(
                &node.pool, &provider, (root.path(), &node.shared.token_hash), (CHANNEL, Some(&node.key)),
            )
            .await
            .as_deref(),
            Some(conversation),
        );
        assert_eq!(
            crate::services::chat::resume_launch_state_for_tests(&node.shared, channel()).await,
            Some((Some(conversation.into()), own.into())),
        );
        sqlx::query("UPDATE sessions SET cwd = $2 WHERE session_key = $1")
            .bind(&node.key).bind(rotated.to_str().unwrap()).execute(&node.pool).await.unwrap();
        assert!(matches!(
            resume(ResumePreviousOptions::default()).await,
            Err(crate::services::session_resume::ResumeRebindError::NoPreviousSession)
        ));

        let pick = |id: &str| ResumePreviousOptions { session_id: Some(id.into()), cwd: None };
        let resumed = resume(pick(past)).await.unwrap();
        assert_eq!((resumed.target_cwd.as_str(), resumed.target_session_id.as_str()), (own, past));
        if !unhosted {
            until("the process of the left conversation is closed", async || running.is_finished()).await;
        }
        let renewed = std::fs::metadata(&transcripts[0]).unwrap().modified().unwrap();
        assert!(renewed.elapsed().unwrap() < Duration::from_secs(86_400));
        for refused in [taken, elsewhere, expired] {
            assert!(resume(pick(refused)).await.is_err(), "{refused}");
        }
        let moved = ResumePreviousOptions { cwd: Some(rotated.to_str().unwrap().into()), ..pick(elsewhere) };
        assert!(resume(moved).await.is_err());
        let untouched = std::fs::metadata(&transcripts[1]).unwrap().modified().unwrap();
        assert!(untouched.elapsed().unwrap() > Duration::from_secs(2 * 86_400));
        assert_eq!(
            agy_delivery::recorded_resume_selector(
                &node.pool, &provider, (root.path(), &node.shared.token_hash), (CHANNEL, Some(&node.key)),
            )
            .await
            .as_deref(),
            Some(past),
        );
        assert_eq!(
            crate::services::chat::resume_launch_state_for_tests(&node.shared, channel()).await,
            Some((Some(past.into()), own.into())),
        );
        let stale = crate::services::agy_acp::session_files::record_conversation_for_tests(
            &profile, conversation, &[folder], "앞 대화",
        );
        let modified = std::time::SystemTime::now() - Duration::from_secs(8 * 86_400);
        std::fs::File::open(stale).unwrap().set_modified(modified).unwrap();
        let offered = crate::services::chat::actions::session_choices(
            &node.shared, &provider, channel(), "", std::time::Instant::now() + WAIT,
        )
        .await;
        assert_eq!(offered, Some(Vec::new()));
        if unhosted {
            std::fs::File::open(&transcripts[0]).unwrap().set_modified(modified).unwrap();
            let transition = node.shared.session_transition_locks.acquire(channel()).await.unwrap();
            let mut selected = Some(past.to_owned());
            let target = previous_provider_session::ExpiryTarget {
                cutoff: None,
                notice: &mut false,
                mode: crate::services::turn_host::ExecutionMode::NonTerminal,
                cwd: own,
                key: Some(&node.key),
                logical: Some(logical),
                transition: &transition,
                current: None,
            };
            let expired = previous_provider_session::expire_before_resume(
                &node.shared, &provider, channel(), target, (&mut selected, &mut false, &mut "resume"),
            ).await;
            assert_eq!(expired, Ok(true));
            drop(transition);
            let raw_channel = CHANNEL.to_string();
            let turn = crate::db::session_transcripts::PersistSessionTranscript {
                turn_id: "after-card", session_key: Some(&node.key), channel_id: Some(&raw_channel),
                agent_id: None, provider: Some("antigravity"), user_message: "새 글", assistant_message: "새 답",
                events: &[], duration_ms: None, turn_started_at_millis: None,
            };
            assert!(crate::db::session_transcripts::persist_turn_db(Some(&node.pool), turn).await.unwrap());
            sqlx::query("UPDATE sessions SET claude_session_id = $2, raw_provider_session_id = $2 WHERE session_key = $1")
                .bind(&node.key).bind(conversation).execute(&node.pool).await.unwrap();
            let restored = resume(ResumePreviousOptions::default()).await.unwrap();
            assert_eq!(restored.target_session_id, past);
            assert_eq!(agy_delivery::recorded_resume_selector(
                &node.pool, &provider, (root.path(), &node.shared.token_hash), (CHANNEL, Some(&node.key)),
            ).await.as_deref(), Some(past));
        }
        assert_eq!(node.effects(&rig).await.closes(), 0);
        running.abort();
        node.finish().await;
    });
    drop(home_env);
}

#[test]
fn restart_closes_a_rowless_active_hosted_turn_pg() {
    let Some((rig, runtime)) =
        rig_child("restart_channel_tests::restart_closes_a_rowless_active_hosted_turn_pg")
    else {
        return;
    };
    runtime.block_on(async {
        let node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
        seed_selector(&node).await;
        install_owner(&node).await;
        test_turn::start(&node.shared, channel(), 51, "restart-no-row").await;
        let reply = invoke_command(&node, 900_812_802, "/restart").await;
        assert!(
            reply
                .last()
                .is_some_and(|text| text.contains("기존 세션 종료를 확인")),
            "{reply:?}"
        );
        ended(&node, &rig, 1, true).await;
        assert!(test_turn::active(&node.shared, channel()).await.is_none());
        node.finish().await;
    });
}

#[test]
fn restart_keeps_claude_inputs_until_a_failed_settlement_recovers_pg() {
    failed_settlement_recovers(
        "restart_channel_tests::restart_keeps_claude_inputs_until_a_failed_settlement_recovers_pg",
        ProviderKind::Claude,
        false,
    );
}

#[test]
fn restart_keeps_codex_inputs_until_a_failed_settlement_recovers_pg() {
    failed_settlement_recovers(
        "restart_channel_tests::restart_keeps_codex_inputs_until_a_failed_settlement_recovers_pg",
        ProviderKind::Codex,
        false,
    );
}

#[test]
fn restart_keeps_unanswered_input_when_disconnect_also_fails_pg() {
    failed_settlement_recovers(
        "restart_channel_tests::restart_keeps_unanswered_input_when_disconnect_also_fails_pg",
        ProviderKind::Codex,
        true,
    );
}

use crate::services::chat::terminal::relay_e2e::discord_mock;
use crate::services::turn_orchestrator::queued_head::v2::Fault;

use crate::services::chat::finish::active_supply;
use crate::services::chat::input::test_fixture::StoredRuntime;

async fn assert_join_not_replayed(
    node: &Node,
    original: crate::services::turn_orchestrator::PendingQueueItem,
) {
    let admitted = node
        .shared
        .mailbox(channel())
        .v2_request(move |slot| {
            slot.as_mut()
                .unwrap()
                .enqueue(&original)
                .map_err(String::from)
        })
        .await
        .unwrap();
    assert!(!admitted);
    assert!(items(node).await.is_empty());
    assert!(retained(node).await.is_empty());
    assert!(!writer_check(node).await);
}

#[test]
fn codex_clear_finishes_when_the_second_input_joins_during_capture_pg() {
    codex_clear_finishes_after_capture(
        "restart_channel_tests::codex_clear_finishes_when_the_second_input_joins_during_capture_pg",
        true,
    );
}

#[test]
fn codex_clear_finishes_when_the_turn_settles_during_capture_pg() {
    codex_clear_finishes_after_capture(
        "restart_channel_tests::codex_clear_finishes_when_the_turn_settles_during_capture_pg",
        false,
    );
}

fn codex_clear_finishes_after_capture(name: &str, joins: bool) {
    use crate::services::chat::actions::control::native::AFTER_CLEAR_CAPTURE;
    use crate::services::chat::dl_turn_finalizer_unix_test_host::native_root_tests::{
        RunningTurn, prepare_steered_group,
    };
    use crate::services::chat::shared_state::ChannelOwners;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;

    let Some((rig, runtime)) = rig_child(name) else {
        return;
    };
    let root = crate::config::runtime_root()
        .unwrap()
        .canonicalize()
        .unwrap();
    runtime.block_on(async {
        let provider = ProviderKind::Codex;
        let state = hosted::HostedState::Bound;
        let node = Node::bind_booted(&rig, Some(state), None, &provider, 1).await;
        install_owner(&node).await;
        let shared = &node.shared;
        let http = Arc::new(serenity::Http::new(""));
        shared
            .turn_view_reconciler
            .record_test_reactions(test_outbound(http.clone()));
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let namespace = format!("codex/{}", shared.token_hash);
        let active = ActivationRoot::activate(&authority, &root, &namespace).unwrap();
        let owners = ChannelOwners::new(active).unwrap().enable_clear();
        assert!(shared.restart.native_channel_owners.set(owners).is_ok());
        let record = rig.record_as((&shared.token_hash, &node.key), state, "codex");
        let at = record.location.unwrap();
        let target = json!({"host":at.host, "root":at.socket_addr, "owner":record.owner.logical_key,
            "execution_nonce":record.execution_nonce});
        let (receipt, original) = if joins {
            let receipt = prepare_steered_group(
                shared,
                &root,
                CHANNEL,
                target,
                "",
                &[(CHANNEL + 2, "second")],
            )
            .await;
            let original = shared
                .mailbox(channel())
                .v2_request(|slot| {
                    Ok(slot.as_ref().unwrap().snapshot.retained_inputs[0]
                        .input
                        .original
                        .clone())
                })
                .await
                .unwrap();
            (receipt, Some(original))
        } else {
            let turn = RunningTurn::start(shared, &root, CHANNEL, target).await;
            let settling = shared.clone();
            let receipt: futures::future::BoxFuture<'static, ()> =
                Box::pin(async move { turn.end(&settling).await });
            (receipt, None)
        };
        let clear =
            clear_channel_session_state(turn_io(&http), shared, &provider, channel(), "/clear");
        let report = AFTER_CLEAR_CAPTURE
            .scope(std::cell::Cell::new(Some(receipt)), clear)
            .await
            .unwrap();
        if joins {
            assert!(shared.turn_view_reconciler.ops().iter().any(|op| {
                op.target.message_id.get() == CHANNEL + 2 && op.emoji == '➕' && op.add
            }));
        }
        assert!(report.confirmed(), "{report:?}");
        assert_eq!(report.discarded_count(), Some(0));
        assert_eq!(
            rig.writes(),
            [(hosted::SINGLE_PANE_TERMINATION.to_owned(), at.pane_id)]
        );
        if let Some(original) = original {
            assert_join_not_replayed(&node, original).await;
        }
        node.finish().await;
    });
}

#[test]
fn codex_clear_recovers_a_receipted_join_after_restart_pg() {
    recover_receipted_join(
        "restart_channel_tests::codex_clear_recovers_a_receipted_join_after_restart_pg",
        true,
    );
}

#[test]
fn codex_writer_releases_a_receipted_join_after_exit_pg() {
    recover_receipted_join(
        "restart_channel_tests::codex_writer_releases_a_receipted_join_after_exit_pg",
        false,
    );
}

fn recover_receipted_join(name: &str, clear: bool) {
    use crate::services::chat::dl_turn_finalizer_unix_test_host::native_root_tests::steered_group;
    use crate::services::chat::session_termination::terminate_explicit_session_for_test;

    let Some((rig, runtime)) = rig_child(name) else {
        return;
    };
    let guard = crate::config::TestRuntimeRootGuard::new();
    let root = guard.path().canonicalize().unwrap();
    runtime.block_on(async {
        let provider = ProviderKind::Codex;
        let state = hosted::HostedState::Bound;
        let mut node = Node::bind_booted(&rig, Some(state), None, &provider, 1).await;
        let stored = StoredRuntime::at(&root);
        stored.attach(&node.shared);
        install_owner(&node).await;
        let http = Arc::new(serenity::Http::new(""));
        node.shared
            .turn_view_reconciler
            .record_test_reactions(test_outbound(http.clone()));
        let persistence =
            crate::services::chat::queue_persistence_context(&node.shared, &provider, channel());
        node.shared
            .mailbox(channel())
            .v2_request(move |slot| {
                let queue = slot.as_mut().unwrap();
                let (proof, settled) =
                    queue.capture_native_clear(&persistence, channel(), |_| true)?;
                queue.remove_native_clear(
                    &persistence,
                    channel(),
                    uuid::Uuid::new_v4(),
                    &proof,
                    &settled,
                )
            })
            .await
            .unwrap();
        let record = rig.record_as((&node.shared.token_hash, &node.key), state, "codex");
        let at = record.location.unwrap();
        let target = json!({"host":at.host, "root":at.socket_addr, "owner":record.owner.logical_key,
            "execution_nonce":record.execution_nonce});
        steered_group(&node.shared, &root, CHANNEL, target, "second", &["second"]).await;
        let request = OperatorTerminate {
            session_key: node.key.clone(),
            execution_nonce: record.execution_nonce,
        };
        assert_eq!(
            terminate_explicit_session_for_test(request, node.shared.clone(), &node.pool).await,
            TerminationResult::Retired
        );
        node.registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        node.shared = stored.restart(node.shared).await;
        install_owner(&node).await;
        let snapshot = node
            .shared
            .mailbox(channel())
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert!(snapshot["native_clear"].is_array());
        assert_eq!(snapshot["items"], json!([]));
        let kept = &snapshot["retained_inputs"][0];
        assert_eq!(kept["input"]["phase"], "may_have_sent");
        assert_eq!(kept["disposition"], "native_held");
        assert_eq!(kept["reason"]["kind"], "unconfirmed");
        let (discord, server) = refusing_gateway(&node).await;
        if !clear {
            writer_check(&node).await;
            assert_notices(&discord, 0);
            assert!(
                retained(&node)
                    .await
                    .iter()
                    .any(|(text, _)| text == "second")
            );
            assert!(items(&node).await.is_empty());
        }
        discord.allow_channel(CHANNEL);
        if clear {
            let report = clear_channel_session_state(
                turn_io(&http),
                &node.shared,
                &provider,
                channel(),
                "/clear",
            )
            .await
            .unwrap();
            assert!(report.confirmed(), "{report:?}");
            assert_eq!(report.discarded_count(), Some(0));
        } else {
            writer_check(&node).await;
            told_once(&discord);
        }
        assert!(retained(&node).await.is_empty());
        let held = node.shared.clone();
        let release = tokio::spawn(async move { drop(held) });
        node.shared = stored.restart(node.shared).await;
        release.await.unwrap();
        install_owner(&node).await;
        let owners = node.shared.restart.native_channel_owners.get().unwrap();
        let owner = owners.channel(CHANNEL).await.unwrap();
        assert_eq!(
            owner
                .lock()
                .await
                .settlement()
                .clear_fence()
                .map(|progress| progress.confirmed()),
            clear.then_some(true)
        );
        let original = serde_json::from_value(kept["input"]["original"].clone()).unwrap();
        assert_join_not_replayed(&node, original).await;
        assert_notices(&discord, usize::from(!clear));
        if !clear {
            assert!(
                discord
                    .channel_posts
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(channel, text)| {
                        *channel == CHANNEL
                            && text.contains("이 글에 대한 답을 마치지 못했어요")
                            && text.contains("second")
                    })
            );
        }
        server.abort();
        assert_eq!(
            rig.writes(),
            [(hosted::SINGLE_PANE_TERMINATION.to_owned(), at.pane_id)]
        );
        node.finish().await;
    });
}

async fn steer_inputs(
    node: &Node,
    root: &std::path::Path,
    answered: &str,
    seed_markers: bool,
    first: u64,
) -> StoredRuntime {
    use crate::services::chat::dl_turn_finalizer_unix_test_host::native_root_tests::prepare_steered_group;
    node.shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(serenity::Http::new(""))));
    let stored = StoredRuntime::at(root);
    stored.attach(&node.shared);
    let target = json!({"host":"herdr_core", "root":crate::config::runtime_root().unwrap(),
        "owner":node.key.rsplit_once(':').unwrap().1, "execution_nonce":hosted::EXECUTION});
    if seed_markers {
        assert!(
            crate::services::chat::marks::note_intake_turn_started_current_with_attempt(
                &node.shared,
                channel(),
                MessageId::new(CHANNEL + 3),
                "restart_fixture",
            )
            .await
            .delivered()
        );
        assert_eq!(applied_marker(CHANNEL + 3).as_deref(), Some("pending"));
    }
    let inputs = [(first, "earlier"), (CHANNEL + 3, "later")];
    prepare_steered_group(&node.shared, root, CHANNEL, target, answered, &inputs)
        .await
        .await;
    stored
}

fn fail_the_queue_after_the_close(node: &Node) {
    let mailbox = node.shared.mailbox(channel());
    probe_before_postlude(Box::new(move || {
        Box::pin(async move { queue_fault(&mailbox, Fault::Before).await })
    }));
}

async fn refusing_gateway(
    node: &Node,
) -> (discord_mock::DiscordMockState, tokio::task::JoinHandle<()>) {
    let discord = discord_mock::DiscordMockState::new();
    let (proxy, gateway, server) = discord_mock::start(discord.clone()).await;
    let context = crate::services::chat::test_fixtures::serenity_context(proxy, gateway).await;
    crate::services::chat::ready_gateway_for_test(&node.shared, context);
    (discord, server)
}

fn told_once(discord: &discord_mock::DiscordMockState) {
    assert_notices(discord, 1);
}

fn assert_notices(discord: &discord_mock::DiscordMockState, count: usize) {
    let posts = discord.channel_posts.lock().unwrap();
    let told = posts
        .iter()
        .filter(|(_, text)| text.contains("이 글에 대한 답을 마치지 못했어요"));
    assert_eq!(
        told.count(),
        count,
        "only unanswered inputs should have a resend notice: {posts:?}"
    );
}

async fn writer_check(node: &Node) -> bool {
    use crate::services::tui_o::{shadow::ShadowProvider, writer::binding::ChannelBindingLog};
    let provider = match node.shared.provider {
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => ShadowProvider::Claude,
    };
    let bindings = Arc::new(ChannelBindingLog::new(CHANNEL, provider));
    let port = active_supply::port(CHANNEL, node.shared.clone(), bindings);
    let owed = port.inner.retry_pending();
    if owed {
        port.inner.retry().await;
    }
    owed
}

async fn writer_settles(node: &Node) {
    until("the writer's own check leaves nothing owed", async || {
        !writer_check(node).await
    })
    .await;
}

async fn queue_fault(
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    fault: Fault,
) {
    mailbox
        .v2_request(move |slot| {
            slot.as_mut().ok_or("owner missing")?.fault = fault;
            Ok(())
        })
        .await
        .unwrap();
}

fn complete_launches(launched: Arc<Mutex<Vec<String>>>) {
    let guard = install_root_recovery_launch(
        channel(),
        Box::new(move |owner, text| {
            launched.lock().unwrap().push(text.to_owned());
            complete_launches(launched);
            tokio::spawn(owner.complete_locally());
            Ok(())
        }),
    );
    std::mem::forget(guard);
}

fn complete_marked_launches(
    launched: Arc<Mutex<Vec<String>>>,
    runtime: Arc<Mutex<std::sync::Weak<SharedData>>>,
) {
    use crate::services::chat::marks::{
        note_intake_turn_cleared_current_if_attempt_matches,
        note_intake_turn_started_current_with_attempt,
    };
    let guard = install_root_recovery_launch(
        channel(),
        Box::new(move |owner, text| {
            let message = MessageId::new(owner.claim().front().1.message_id);
            let shared = runtime.lock().unwrap().upgrade().unwrap();
            complete_marked_launches(launched.clone(), runtime);
            let text = text.to_owned();
            tokio::spawn(async move {
                if ![CHANNEL + 3, CHANNEL + 4].contains(&message.get()) {
                    launched.lock().unwrap().push(text);
                    owner.complete_locally().await;
                    return;
                }
                let attempt = note_intake_turn_started_current_with_attempt(
                    &shared,
                    channel(),
                    message,
                    "resumed_fixture_start",
                )
                .await;
                assert!(attempt.attempt().is_some());
                assert_eq!(applied_marker(message.get()).as_deref(), Some("pending"));
                assert!(
                    note_intake_turn_cleared_current_if_attempt_matches(
                        &shared,
                        channel(),
                        message,
                        attempt.attempt(),
                        "resumed_fixture_end",
                    )
                    .await
                );
                assert!(applied_marker(message.get()).is_none());
                launched.lock().unwrap().push(text);
                owner.complete_locally().await;
            });
            Ok(())
        }),
    );
    std::mem::forget(guard);
}

fn applied_marker(message: u64) -> Option<String> {
    let path = runtime_store::discord_turn_view_reconciler_root()
        .unwrap()
        .join("intake_user_message")
        .join(format!("{CHANNEL}-{message}.json"));
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["applied"]
        .as_str()
        .map(str::to_owned)
}

fn visible_markers(node: &Node, message: u64) -> std::collections::BTreeSet<char> {
    let mut visible = std::collections::BTreeSet::from(['⏳']);
    for op in node.shared.turn_view_reconciler.ops() {
        if op.target.message_id.get() == message {
            if op.add {
                visible.insert(op.emoji);
            } else {
                visible.remove(&op.emoji);
            }
        }
    }
    visible
}

fn failed_settlement_recovers(test: &str, provider: ProviderKind, disconnect_fails: bool) {
    let Some((rig, runtime)) = rig_child(test) else {
        return;
    };
    let root = crate::config::runtime_root()
        .unwrap()
        .canonicalize()
        .unwrap();
    runtime.block_on(async {
        let node = Node::bind_for(&rig, Some(hosted::HostedState::Bound), None, &provider).await;
        install_owner(&node).await;
        let _stored = steer_inputs(&node, &root, "earlier", true, CHANNEL + 2).await;
        let (prior, marker) = if provider == ProviderKind::Codex {
            (None, '➕')
        } else {
            (Some("pending"), '⏳')
        };
        assert_eq!(applied_marker(CHANNEL + 3).as_deref(), prior);
        assert_eq!(visible_markers(&node, CHANNEL + 3), [marker].into());
        if disconnect_fails {
            refuse_disconnect(&node).await;
        }
        fail_the_queue_after_the_close(&node);
        let wakes = Wakes::observe(&node.shared);
        let response = invoke_command(&node, 900_812_830, "/restart").await;
        if disconnect_fails {
            allow_disconnect(&node).await;
        }
        wakes.after_reopen().await;
        queue_fault(&node.shared.mailbox(channel()), Fault::None).await;
        let (discord, server) = refusing_gateway(&node).await;
        let launched = Arc::new(Mutex::new(Vec::new()));
        complete_marked_launches(
            launched.clone(),
            Arc::new(Mutex::new(Arc::downgrade(&node.shared))),
        );
        owner_pass(&node).await;
        assert!(writer_check(&node).await);
        assert_eq!(
            prior_of(&node, 900_812_830).await,
            Ok(SeedStatus::Queued),
            "an unfinished settlement keeps the greeting: {:?}",
            retained(&node).await
        );
        assert_eq!(items(&node).await, [GREETING, "later"]);
        assert_eq!(applied_marker(CHANNEL + 3).as_deref(), Some("queued"));
        assert_eq!(visible_markers(&node, CHANNEL + 3), ['📬'].into());
        assert!(launched.lock().unwrap().is_empty());

        discord.allow_channel(CHANNEL);
        wake_drive_for_test(&node.shared, channel());
        until("the greeting and the waiting input start", async || {
            launched.lock().unwrap().len() >= 2 && items(&node).await.is_empty()
        })
        .await;
        writer_settles(&node).await;
        assert_eq!(*launched.lock().unwrap(), [GREETING, "later"]);
        assert!(applied_marker(CHANNEL + 3).is_none());
        assert!(visible_markers(&node, CHANNEL + 3).is_empty());
        told_once(&discord);
        assert!(
            response
                .last()
                .is_some_and(|text| text.contains("답변 중 받은 글을 정리하고 있어요")),
            "{response:?}"
        );
        drop(wakes);
        server.abort();
        node.finish().await;
    });
}

async fn switch_with_pending_inputs(node: &Node) -> Vec<String> {
    fail_the_queue_after_the_close(node);
    let wakes = Wakes::observe(&node.shared);
    let data = data(node);
    let asked = switch_terminal_for_tests(&data, channel(), "rex", "900812831");
    let told = tokio::time::timeout(WAIT, asked).await.unwrap().unwrap();
    wakes.after_reopen().await;
    told
}

#[test]
fn a_switched_card_input_is_offered_once_and_the_next_message_starts_pg() {
    use crate::services::chat::test_fixtures::discord_http::{MockDiscord, message_json};
    let name = "restart_channel_tests::a_switched_card_input_is_offered_once_and_the_next_message_starts_pg";
    let Some((rig, cores, runtime, root)) = terminal_child(name, None) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = terminal_node(&rig, &cores, None).await;
        let first = 13_656_131_243_245_009_339_u64;
        let root = root.path().canonicalize().unwrap();
        let _stored = steer_inputs(&node, &root, "earlier", false, first).await;
        switch_with_pending_inputs(&node).await;
        queue_fault(&node.shared.mailbox(channel()), Fault::None).await;
        let mut config = crate::config_live_reload::current()
            .map(|c| (*c).clone())
            .unwrap_or_default();
        config.agents = serde_yaml::from_str(&format!(
            "[{{id: relay, name: Relay, provider: claude, channels: {{claude: '{CHANNEL}'}}}}]"
        ))
        .unwrap();
        crate::config_live_reload::install(config);
        let (_gateway, server) = refusing_gateway(&node).await;
        let discord = MockDiscord::start_with_request(|method, _, bytes| {
            let request = serde_json::from_slice::<Value>(bytes).unwrap_or_default();
            let response = if *method == axum::http::Method::GET {
                (
                    200,
                    json!({"id":CHANNEL.to_string(),"type":0,"name":"desk","guild_id":"12"}),
                )
            } else if request["nonce"].as_str().is_some_and(|n| n.len() > 25) {
                (
                    400,
                    json!({"code":50035,"message":"nonce exceeds 25 characters"}),
                )
            } else {
                (
                    200,
                    message_json(CHANNEL + 90, CHANNEL, 99, "", "2026-10-02T00:00:00+00:00"),
                )
            };
            std::future::ready(Some(response))
        })
        .await;
        let _rest = crate::services::chat::state::test_rest::install(discord.http.clone());
        let launched = Arc::new(Mutex::new(Vec::new()));
        complete_launches(launched.clone());
        tokio::time::timeout(WAIT, writer_check(&node))
            .await
            .unwrap();
        for _ in 0..2 {
            tokio::time::timeout(WAIT, owner_pass(&node)).await.unwrap();
        }
        let sent = discord.requests_for(CHANNEL);
        let notices: Vec<_> = sent
            .iter()
            .filter(|r| r.starts_with("POST ") && r.contains("이 글에 대한 답을 마치지 못했어요"))
            .collect();
        assert_eq!(
            *launched.lock().unwrap(),
            ["later"],
            "notice attempts: {notices:?}"
        );
        assert_eq!(notices.len(), 1, "{sent:?}");
        let card = notices[0];
        assert!(
            card.contains("earlier") && card.contains("다시 보내기"),
            "{card}"
        );
        assert!(!card.contains("message_reference") && !card.contains("discord.com/channels/"));
        end_switch(CHANNEL, false);
        server.abort();
        node.finish().await;
    });
}

#[test]
fn terminal_keeps_claude_inputs_until_a_failed_settlement_recovers_pg() {
    recover_terminal(
        "restart_channel_tests::terminal_keeps_claude_inputs_until_a_failed_settlement_recovers_pg",
        Recovery::Periodic,
    );
}

#[test]
fn terminal_returns_older_input_before_a_new_arrival_pg() {
    recover_terminal(
        "restart_channel_tests::terminal_returns_older_input_before_a_new_arrival_pg",
        Recovery::Arrival,
    );
}

#[test]
fn terminal_replays_unanswered_input_after_boot_without_discord_pg() {
    recover_terminal(
        "restart_channel_tests::terminal_replays_unanswered_input_after_boot_without_discord_pg",
        Recovery::Boot,
    );
}

#[test]
fn terminal_replays_unanswered_input_when_disconnect_also_fails_pg() {
    recover_terminal(
        "restart_channel_tests::terminal_replays_unanswered_input_when_disconnect_also_fails_pg",
        Recovery::Disconnect,
    );
}

#[derive(PartialEq)]
enum Recovery {
    Periodic,
    Arrival,
    Boot,
    Disconnect,
}

async fn refuse_disconnect(node: &Node) {
    sqlx::query("ALTER TABLE sessions ADD CONSTRAINT refuse_disconnect CHECK (status <> 'disconnected') NOT VALID")
        .execute(&node.pool)
        .await
        .unwrap();
}

async fn allow_disconnect(node: &Node) {
    sqlx::query("ALTER TABLE sessions DROP CONSTRAINT refuse_disconnect")
        .execute(&node.pool)
        .await
        .unwrap();
}

fn recover_terminal(test: &str, recovery: Recovery) {
    let Some((rig, cores, runtime, root)) = terminal_child(test, None) else {
        return;
    };
    runtime.block_on(async {
        let (mut node, _hosts) = terminal_node(&rig, &cores, None).await;
        let root = root.path().canonicalize().unwrap();
        let answered = if matches!(recovery, Recovery::Boot | Recovery::Disconnect) {
            "later"
        } else {
            "earlier"
        };
        let stored = steer_inputs(&node, &root, answered, false, CHANNEL + 2).await;
        if recovery == Recovery::Disconnect {
            refuse_disconnect(&node).await;
        }
        let told = switch_with_pending_inputs(&node).await;
        if recovery == Recovery::Disconnect {
            allow_disconnect(&node).await;
        }
        if recovery == Recovery::Boot {
            use crate::services::chat::input::start::test_support::owner_input::recover as owner_recover;
            use crate::services::session_host::terminal_switch::restore_choices;
            end_switch(CHANNEL, false);
            node.registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
            node.shared = stored.restart(node.shared).await;
            assert_ne!(runtime_store::allocate_process_generation(), 0);
            restore_choices(&node.pool).await.unwrap();
            assert!(owner_recover(&node.shared, channel()).await);
        } else {
            queue_fault(&node.shared.mailbox(channel()), Fault::None).await;
        }
        let (discord, server) = refusing_gateway(&node).await;
        let launched = Arc::new(Mutex::new(Vec::new()));
        complete_launches(launched.clone());
        let expected = match recovery {
            Recovery::Periodic => {
                assert!(writer_check(&node).await);
                assert_eq!(items(&node).await, ["later"]);
                assert!(launched.lock().unwrap().is_empty());
                discord.allow_channel(CHANNEL);
                vec!["later"]
            }
            Recovery::Arrival => {
                discord.allow_channel(CHANNEL);
                waiting(&node).await;
                (node.shared.owner_wake)(&node.shared, channel());
                vec!["later", WAITING]
            }
            Recovery::Boot | Recovery::Disconnect => {
                discord.allow_channel(CHANNEL);
                writer_settles(&node).await;
                vec!["earlier"]
            }
        };
        until("the waiting inputs start", async || {
            launched.lock().unwrap().len() >= expected.len() && items(&node).await.is_empty()
        })
        .await;
        writer_settles(&node).await;
        assert_eq!(*launched.lock().unwrap(), expected);
        told_once(&discord);
        assert!(
            told.iter()
                .any(|text| text.contains("답변 중 받은 글을 정리하고 있어요")),
            "{told:?}"
        );
        end_switch(CHANNEL, false);
        server.abort();
        node.finish().await;
    });
}

async fn rex_node(rig: &hosted::P11TerminationRig, [hc, rex]: &Cores) -> (Node, impl Drop) {
    let bound = Some(hosted::HostedState::Bound);
    let node = Node::bind_booted(rig, bound, None, &ProviderKind::Claude, 1).await;
    seed_selector(&node).await;
    let row = (&*node.shared.token_hash, &*node.key);
    let mut record = rig.record_as(row, hosted::HostedState::Bound, "claude");
    let hosts = rex.take_over_stored(&node.pool, &mut record, &[hc]).await;
    begin_switch(CHANNEL, HostKind::Rex, None);
    end_switch(CHANNEL, true);
    install_owner(&node).await;
    {
        let session = &mut rex.world().sessions[0];
        session.conversation = SELECTOR.into();
        session.resumes = ["claude", "--resume"];
        session.report_task("working");
    }
    (node, hosts)
}

async fn ask_hc(node: &Node, id: &str) -> Vec<String> {
    let data = data(node);
    let asked = switch_terminal_for_tests(&data, channel(), "hc", id);
    tokio::time::timeout(WAIT, asked).await.unwrap().unwrap()
}

async fn left_rex(node: &Node, [_, rex]: &Cores, told: &[String]) {
    let moved = [
        "기존 세션 종료를 확인했어요.",
        "다음 글부터 hc에서 이어 가요.",
    ];
    assert!(told.ends_with(&moved.map(String::from)), "{told:?}");
    assert_eq!(switching(CHANNEL), Some(HostKind::HerdrCore));
    assert_eq!(hosted::row(&node.pool, &node.key).await, retired());
    assert!(!rex.world().sessions[0].live);
    assert!(test_turn::active(&node.shared, channel()).await.is_none());
    end_switch(CHANNEL, false);
}

enum FirstPost {
    Open,
    Answered,
    Unreadable,
    Refused,
}

#[test]
fn terminal_moves_running_hc_to_rex_and_tells_first_post_once_pg() {
    move_first_post(
        "restart_channel_tests::terminal_moves_running_hc_to_rex_and_tells_first_post_once_pg",
        FirstPost::Open,
        1,
    );
}

#[test]
fn terminal_preserves_the_answer_before_the_writer_polls_pg() {
    move_first_post(
        "restart_channel_tests::terminal_preserves_the_answer_before_the_writer_polls_pg",
        FirstPost::Answered,
        0,
    );
}

#[test]
fn terminal_tells_the_first_post_if_its_log_disappears_pg() {
    move_first_post(
        "restart_channel_tests::terminal_tells_the_first_post_if_its_log_disappears_pg",
        FirstPost::Unreadable,
        1,
    );
}

#[test]
fn terminal_moves_and_retries_a_refused_first_notice_pg() {
    move_first_post(
        "restart_channel_tests::terminal_moves_and_retries_a_refused_first_notice_pg",
        FirstPost::Refused,
        1,
    );
}

fn move_first_post(name: &str, case: FirstPost, expected: usize) {
    use crate::services::chat::dl_turn_finalizer_unix_test_host::native_root_tests::RunningTurn;
    let Some((rig, cores, runtime, root)) = terminal_child(name, None) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = bound_hc_node(&rig, &cores, None, 1).await;
        let root = root.path().canonicalize().unwrap();
        let stored = StoredRuntime::at(&root);
        stored.attach(&node.shared);
        let (discord, server) = refusing_gateway(&node).await;
        if !matches!(case, FirstPost::Refused) {
            discord.allow_channel(CHANNEL);
        }
        node.shared
            .turn_view_reconciler
            .record_test_reactions(test_outbound(Arc::new(serenity::Http::new(""))));
        let target = json!({"host":"herdr_core", "root":crate::config::runtime_root().unwrap(),
            "owner":node.key.rsplit_once(':').unwrap().1, "execution_nonce":hosted::EXECUTION});
        let mut turn = RunningTurn::start(&node.shared, &root, CHANNEL, target).await;
        let _log = turn.log_at(&root).await;
        match case {
            FirstPost::Answered => turn.answered(),
            FirstPost::Unreadable => {
                std::fs::remove_file(root.join("runtime/running.jsonl")).unwrap()
            }
            FirstPost::Open | FirstPost::Refused => {}
        }
        let told = switch_terminal_for_tests(&data(&node), channel(), "rex", "900812845")
            .await
            .unwrap();
        assert_eq!(switching(CHANNEL), Some(HostKind::Rex), "{told:?}");
        assert_eq!(hosted::row(&node.pool, &node.key).await, retired());
        assert!(!cores[0].world().sessions[0].live);
        assert!(test_turn::active(&node.shared, channel()).await.is_none());
        if matches!(case, FirstPost::Refused) {
            assert_notices(&discord, 0);
            discord.allow_channel(CHANNEL);
            assert!(writer_check(&node).await);
        }
        writer_check(&node).await;
        assert_notices(&discord, expected);
        turn.assert_retired(matches!(case, FirstPost::Answered))
            .await;
        server.abort();
        node.finish().await;
    });
}

#[test]
fn terminal_leaves_rex_when_its_turn_ends_during_the_close_pg() {
    let name = "restart_channel_tests::terminal_leaves_rex_when_its_turn_ends_during_the_close_pg";
    leaves_rex_as_its_turn_ends(name, true);
}

#[test]
fn terminal_leaves_rex_while_its_ended_turn_still_settles_pg() {
    let name = "restart_channel_tests::terminal_leaves_rex_while_its_ended_turn_still_settles_pg";
    leaves_rex_as_its_turn_ends(name, false);
}

fn leaves_rex_as_its_turn_ends(name: &str, during_close: bool) {
    use crate::services::chat::dl_turn_finalizer_unix_test_host::native_root_tests::RunningTurn;
    let Some((rig, cores, runtime, root)) = terminal_child(name, None) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = rex_node(&rig, &cores).await;
        node.shared
            .turn_view_reconciler
            .record_test_reactions(test_outbound(Arc::new(serenity::Http::new(""))));
        let root = root.path().canonicalize().unwrap();
        let stored = StoredRuntime::at(&root);
        stored.attach(&node.shared);
        let target = json!({"host":"herdr_core", "root":crate::config::runtime_root().unwrap(),
            "owner":node.key.rsplit_once(':').unwrap().1, "execution_nonce":hosted::EXECUTION});
        let turn = RunningTurn::start(&node.shared, &root, CHANNEL, target).await;
        if during_close {
            let shared = node.shared.clone();
            probe_after_close(Box::new(move || {
                Box::pin(async move { turn.end(&shared).await })
            }));
        } else {
            turn.settling(&node.shared).await;
        }
        let told = ask_hc(&node, "900812842").await;
        assert_eq!(
            told[0].contains("진행 중인 답변은 여기서 멈춰요. 이미 나온 글은 남아요."),
            during_close,
            "{told:?}"
        );
        left_rex(&node, &cores, &told).await;
        node.finish().await;
    });
}

#[test]
fn a_refused_terminal_says_the_engine_stays_and_moves_when_asked_again_pg() {
    let name = "restart_channel_tests::a_refused_terminal_says_the_engine_stays_and_moves_when_asked_again_pg";
    let Some((rig, cores, runtime, _root)) = terminal_child(name, None) else {
        return;
    };
    runtime.block_on(async {
        let (node, _hosts) = rex_node(&rig, &cores).await;
        cores[1].reachable(false);
        let told = ask_hc(&node, "900812843").await;
        let last = told.last().unwrap();
        assert!(
            last.starts_with("터미널 엔진을 바꾸지 않았어요."),
            "{told:?}"
        );
        assert!(!last.contains("습니다"), "{told:?}");
        assert_eq!(
            last.matches("지금 대화는 그대로 이어져요.").count(),
            1,
            "{told:?}"
        );
        assert!(
            last.contains("기존 세션 종료를 확인하지 못했어요."),
            "{told:?}"
        );
        assert!(told.iter().all(|text| !text.contains("인사말")), "{told:?}");
        assert_eq!(switching(CHANNEL), None);
        cores[1].reachable(true);
        assert!(cores[1].world().sessions[0].live);
        let told = ask_hc(&node, "900812844").await;
        left_rex(&node, &cores, &told).await;
        node.finish().await;
    });
}

#[test]
fn global_stop_ends_busy_executions_and_returns_inputs_once_after_resume_pg() {
    use crate::db::dispatched_sessions::hosted_execution::test_support;
    use crate::services::chat::dl_turn_finalizer_unix_test_host::native_root_tests::{
        RunningTurn, steered_group,
    };
    use crate::services::chat::input::start::test_support::owner_input::{
        OwnerTurn, recover as owner_recover,
    };
    use crate::services::chat::local_api;
    use adk_chat::services::chat::global_stop;

    async fn reconcile(node: &Node, port: u16) -> bool {
        node.shared
            .restart
            .reconcile_done
            .store(true, Ordering::Release);
        local_api::with_scoped_for_tests(
            port,
            None,
            global_stop::apply(&node.shared, &node.pool, &mut None),
        )
        .await
        .unwrap()
    }

    async fn restart_debts(node: &Node) -> Vec<u64> {
        let owners = node.shared.restart.native_channel_owners.get().unwrap();
        let owner = owners.existing(CHANNEL).await.unwrap().unwrap();
        let mut store = owner.lock().await;
        assert!(store.wait_commit().unwrap().is_none());
        store
            .settlement()
            .attempts()
            .filter_map(|(id, _)| store.restart_group(id, hosted::EXECUTION))
            .filter(|(_, pending)| *pending)
            .flat_map(|(attr, _)| attr.originals())
            .collect()
    }

    async fn exit_process(node: &Node) {
        let mailbox = node.shared.mailbox(channel());
        let released = mailbox.v2_request(|slot| Ok(slot.take().is_some())).await;
        assert_eq!(released, Ok(true));
        wake_drive_for_test(&node.shared, channel());
        until("the exited process lets go of its runtime", async || {
            Arc::strong_count(&node.shared) == 1
        })
        .await;
    }

    async fn retired_external(node: &Node, root: &std::path::Path) {
        let managed = serde_json::from_value(raw(node).await).unwrap();
        let transcript = root.join("adopted.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        let mut external = test_support::externally_owned(&managed, &transcript, SELECTOR);
        external.state = hosted::HostedState::Retired;
        sqlx::query(
            "UPDATE sessions SET hosted_execution=$2, status='disconnected' WHERE session_key=$1",
        )
        .bind(&node.key)
        .bind(serde_json::to_value(&external).unwrap())
        .execute(&node.pool)
        .await
        .unwrap();
    }
    const CASE: &str = "ADK_GLOBAL_STOP_RETURN_TEST_CASE";
    let Ok(case) = std::env::var(CASE) else {
        let mut failed = Vec::new();
        for case in [
            "claude",
            "codex",
            "thread",
            "no-paste",
            "external",
            "idle",
            "return-fault",
        ] {
            let home = tempfile::tempdir().unwrap();
            let output = hosted::child_command(
                concat!(
                    module_path!(),
                    "::global_stop_ends_busy_executions_and_returns_inputs_once_after_resume_pg"
                ),
                CHANNEL,
                home.path(),
            )
            .env(CASE, case)
            .output()
            .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let passed = output.status.success() && stdout.contains("1 passed; 0 failed");
            println!("global stop case {case} passed={passed}");
            if !passed {
                let stderr = String::from_utf8_lossy(&output.stderr);
                failed.push(format!("{case}: {stdout}\n{stderr}"));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
        return;
    };
    let Some((rig, runtime)) = rig_child(
        "restart_channel_tests::global_stop_ends_busy_executions_and_returns_inputs_once_after_resume_pg",
    ) else {
        return;
    };
    let guard = crate::config::TestRuntimeRootGuard::with_env_lock();
    let root = guard.path().canonicalize().unwrap();
    let parent = (case == "thread").then_some(CHANNEL + 100);
    let _relation = parent.map(|parent| {
        crate::services::channel_roles::config_projection::remember_thread_parent(
            channel(),
            ChannelId::new(parent),
        );
        force_relation_for_test(CHANNEL, Relation::Child { parent })
    });
    runtime.block_on(async {
        let provider = if case == "codex" {
            ProviderKind::Codex
        } else {
            ProviderKind::Claude
        };
        let bound = Some(hosted::HostedState::Bound);
        let mut node = Node::bind_booted(&rig, bound, None, &provider, 1).await;
        node.sql(
            "UPDATE sessions SET claude_session_id=CASE WHEN provider='claude' THEN $2 ELSE NULL END, raw_provider_session_id=$2 WHERE session_key=$1",
            Some(SELECTOR),
        ).await;
        let conversation = selectors(&node).await;
        assert_eq!(conversation.1.as_deref(), Some(SELECTOR));
        node.sql(
            "UPDATE sessions SET instance_id=$2 WHERE session_key=$1",
            Some(hosted::NODE),
        ).await;
        install_owner(&node).await;
        let stored = StoredRuntime::at(&root);
        stored.attach(&node.shared);
        let target = json!({
            "host":"herdr_core", "root":crate::config::runtime_root().unwrap(),
            "owner":node.key.rsplit_once(':').unwrap().1,
            "execution_nonce":hosted::EXECUTION
        });
        let probes = Arc::new(AtomicUsize::new(0));
        let cancels = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new()
            .route("/api/auth/session", axum::routing::get({
                let probes = probes.clone();
                move || {
                    let probes = probes.clone();
                    async move {
                        probes.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"ok":true}))
                    }
                }
            }))
            .route("/api/turns/{channel}/cancel", axum::routing::post({
                let cancels = cancels.clone();
                move || {
                    let cancels = cancels.clone();
                    async move {
                        cancels.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"ok":true}))
                    }
                }
            }));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let api = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        if case == "idle" {
            node.sql("UPDATE sessions SET status=$2 WHERE session_key=$1", Some("idle")).await;
            let original = raw(&node).await;
            crate::db::global_stop::stop(&node.pool, None).await.unwrap();
            reconcile(&node, port).await;
            assert_eq!(probes.load(Ordering::SeqCst), 1);
            assert_eq!(cancels.load(Ordering::SeqCst), 0);
            assert!(node.shared.restart.input_grants.stopped());
            assert_eq!(raw(&node).await, original);
            assert_eq!(selectors(&node).await, conversation);
            assert!(rig.writes().is_empty());
            assert!(!rig.pane_gone());
            api.abort();
            node.finish().await;
            return;
        }

        let (discord, server) = refusing_gateway(&node).await;
        discord.allow_channel(CHANNEL);
        node.shared
            .turn_view_reconciler
            .record_test_reactions(test_outbound(Arc::new(serenity::Http::new(""))));
        if case == "no-paste" {
            let _turn = RunningTurn::start(&node.shared, &root, CHANNEL, target).await;
            crate::db::global_stop::stop(&node.pool, None)
                .await
                .unwrap();
            reconcile(&node, port).await;
            assert_eq!(probes.load(Ordering::SeqCst), 1);
            assert_eq!(cancels.load(Ordering::SeqCst), 0);
            assert_eq!(hosted::row(&node.pool, &node.key).await, retired());
            assert!(rig.pane_gone());
            assert_eq!(node.effects(&rig).await.closes(), 1);
            assert_eq!(selectors(&node).await, conversation);
            told_once(&discord);
            assert!(node.shared.restart.input_grants.stopped());
            assert!(items(&node).await.is_empty());
            drop(_turn);
            api.abort();
            server.abort();
            node.finish().await;
            return;
        }

        if case == "external" {
            let turn = RunningTurn::start(&node.shared, &root, CHANNEL, target).await;
            retired_external(&node, &root).await;
            crate::db::global_stop::stop(&node.pool, None)
                .await
                .unwrap();
            reconcile(&node, port).await;
            let stopped = cancels.load(Ordering::SeqCst);
            turn.end(&node.shared).await;
            until("the external turn ends", async || {
                test_turn::active(&node.shared, channel()).await.is_none()
            })
            .await;
            let left = raw(&node).await;
            let logs = tempfile::NamedTempFile::new().unwrap();
            let sink = logs.reopen().unwrap();
            crate::logging::test_capture::pin_callsite_interest();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || sink.try_clone().unwrap())
                .finish();
            let capture = tracing::subscriber::set_default(subscriber);
            reconcile(&node, port).await;
            drop(capture);
            let logs = std::fs::read_to_string(logs.path()).unwrap();
            assert_eq!(probes.load(Ordering::SeqCst), 2);
            assert_eq!(raw(&node).await, left);
            assert!(!rig.pane_gone());
            assert_eq!(
                (
                    stopped,
                    cancels.load(Ordering::SeqCst),
                    logs.contains("global stop left a running turn"),
                ),
                (1, 1, false),
                "{logs}"
            );
            api.abort();
            server.abort();
            node.finish().await;
            return;
        }

        use crate::services::chat::marks::{
            TurnViewIdentity, TurnViewOwner, TurnViewReconciler, TurnViewTarget,
        };
        let cold = TurnViewReconciler::default();
        for message in [CHANNEL + 3, CHANNEL + 4] {
            let view = if message == CHANNEL + 3 { &node.shared.turn_view_reconciler } else { &cold };
            let id = MessageId::new(message);
            assert!(
                view.note_turn_started(
                    &node.shared, TurnViewTarget::intake_user_message(channel(), id),
                    TurnViewOwner::for_message(channel(), id, node.shared.restart.current_generation),
                    TurnViewIdentity::IntakeShared, "global_stop_fixture",
                ).await
            );
            assert_eq!(applied_marker(message).as_deref(), Some("pending"));
        }
        drop(cold);
        steered_group(
            &node.shared,
            &root,
            CHANNEL,
            target,
            "completed",
            &["completed", "earlier", "later"],
        )
        .await;
        assert!(items(&node).await.is_empty());
        let (prior, prior_emoji) = if provider == ProviderKind::Codex {
            (None, '➕')
        } else {
            (Some("pending"), '⏳')
        };
        for message in [CHANNEL + 3, CHANNEL + 4] {
            assert_eq!(applied_marker(message).as_deref(), prior);
            assert_eq!(visible_markers(&node, message), [prior_emoji].into());
        }
        crate::db::global_stop::stop(&node.pool, None)
            .await
            .unwrap();
        let launched = Arc::new(Mutex::new(Vec::new()));
        let marker_runtime = Arc::new(Mutex::new(Arc::downgrade(&node.shared)));
        complete_marked_launches(launched.clone(), marker_runtime.clone());
        if case == "return-fault" {
            fail_the_queue_after_the_close(&node);
        }
        reconcile(&node, port).await;
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        assert_eq!(cancels.load(Ordering::SeqCst), 0);
        assert!(node.shared.restart.input_grants.stopped());
        assert_eq!(hosted::row(&node.pool, &node.key).await, retired());
        assert_eq!(selectors(&node).await, conversation);
        if case == "return-fault" {
            assert_eq!(node.effects(&rig).await.closes(), 1);
            assert!(items(&node).await.is_empty());
            assert_eq!(restart_debts(&node).await, [CHANNEL + 4]);
            assert!(launched.lock().unwrap().is_empty());
            queue_fault(&node.shared.mailbox(channel()), Fault::None).await;
            assert_eq!(restart_debts(&node).await, [CHANNEL + 4]);
            reconcile(&node, port).await;
            assert_eq!(probes.load(Ordering::SeqCst), 2);
            assert_eq!(cancels.load(Ordering::SeqCst), 0);
            assert_eq!(node.effects(&rig).await.closes(), 1);
            assert!(restart_debts(&node).await.is_empty());
            assert!(node.shared.restart.input_grants.stopped());
        }
        assert_eq!(items(&node).await, ["earlier", "later"]);
        for message in [CHANNEL + 3, CHANNEL + 4] {
            assert_eq!(applied_marker(message).as_deref(), Some("queued"));
            let ops: Vec<_> = node.shared.turn_view_reconciler.ops().into_iter()
                .filter(|op| op.target.message_id.get() == message)
                .map(|op| (op.emoji, op.add)).collect();
            assert!(ops.ends_with(&[('⏳', false), ('➕', false), ('🔄', false), ('📬', true)]), "{ops:?}");
            assert_eq!(visible_markers(&node, message), ['📬'].into());
        }
        assert!(launched.lock().unwrap().is_empty());
        told_once(&discord);
        assert!(rig.pane_gone());
        server.abort();

        node.registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        exit_process(&node).await;
        node.shared = stored.restart(node.shared).await;
        node.shared.settings.write().await.provider = provider.clone();
        *marker_runtime.lock().unwrap() = Arc::downgrade(&node.shared);
        node.shared
            .turn_view_reconciler
            .record_test_reactions(test_outbound(Arc::new(serenity::Http::new(""))));

        assert_ne!(runtime_store::allocate_process_generation(), 0);
        let still_stopped = crate::db::global_stop::current(&node.pool)
            .await
            .unwrap()
            .is_some();
        assert!(still_stopped);
        node.shared.restart.input_grants.set_stopped(still_stopped);
        let (discord, server) = refusing_gateway(&node).await;
        discord.allow_channel(CHANNEL);
        assert!(owner_recover(&node.shared, channel()).await);
        assert_eq!(selectors(&node).await, conversation);
        reconcile(&node, port).await;
        assert_eq!(cancels.load(Ordering::SeqCst), 0);
        assert_eq!(node.effects(&rig).await.closes(), 1);
        assert_eq!(items(&node).await, ["earlier", "later"]);
        for message in [CHANNEL + 3, CHANNEL + 4] {
            assert_eq!(applied_marker(message).as_deref(), Some("queued"));
        }
        wake_drive_for_test(&node.shared, channel());
        assert!(launched.lock().unwrap().is_empty());
        if let Some(parent) = parent
            && let Some(mailbox) = node.shared.mailbox_peek(ChannelId::new(parent))
        {
            let state = mailbox.snapshot().await;
            assert_eq!(state.queue_depth(), 0);
            assert!(state.active_user_message_id.is_none());
        }

        crate::db::global_stop::resume(&node.pool).await.unwrap();
        assert!(
            crate::db::global_stop::current(&node.pool)
                .await
                .unwrap()
                .is_none()
        );
        assert!(reconcile(&node, port).await);
        assert!(!node.shared.restart.input_grants.stopped());
        wake_drive_for_test(&node.shared, channel());
        until("both returned inputs start exactly once", async || {
            launched.lock().unwrap().len() >= 2
                && items(&node).await.is_empty()
                && !drive::running_for_test(CHANNEL)
        })
        .await;
        let before = OwnerTurn::drive_results(CHANNEL).len();
        wake_drive_for_test(&node.shared, channel());
        until("the actual owner pass settles", async || {
            OwnerTurn::drive_results(CHANNEL)
                .iter()
                .skip(before)
                .any(|result| result == "loop-settled")
                && !drive::running_for_test(CHANNEL)
        })
        .await;
        assert_eq!(*launched.lock().unwrap(), ["earlier", "later"]);
        for message in [CHANNEL + 3, CHANNEL + 4] {
            assert!(applied_marker(message).is_none());
            let ops: Vec<_> = node.shared.turn_view_reconciler.ops().into_iter()
                .filter(|op| op.target.message_id.get() == message)
                .map(|op| (op.emoji, op.add)).collect();
            assert_eq!(ops, [('📬', false), ('⏳', true), ('⏳', false)]);
        }
        assert_eq!(selectors(&node).await, conversation);
        assert!(items(&node).await.is_empty());
        assert!(
            discord
                .channel_posts
                .lock()
                .unwrap()
                .iter()
                .all(|(_, body)| !body.contains("이 글에 대한 답을 마치지 못했어요"))
        );
        assert_eq!(cancels.load(Ordering::SeqCst), 0);
        api.abort();
        server.abort();
        node.finish().await;
    });
}
