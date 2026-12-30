use super::*;
use crate::config::Config;
use std::collections::BTreeMap;

fn reserve(channel: u64) -> test_override::ChannelsGuard {
    let pending = |_: &_, _| Ok(BTreeMap::from([(channel, Adoption::Pending)]));
    let boot = booted(channel, pending);
    assert!(boot.candidate(channel).unwrap().late_adopt_origin());
    test_override::force_boot(boot)
}

fn rebooted(channel: u64, root: &std::path::Path) -> test_override::ChannelsGuard {
    let stored = |channels: &_, _| {
        Ok(crate::services::tui_o::channel_policy::stored(
            Some(root),
            channels,
        ))
    };
    test_override::force_boot(booted(channel, stored))
}

fn booted(
    channel: u64,
    stored: impl FnOnce(
        &std::collections::BTreeSet<u64>,
        bool,
    ) -> std::io::Result<BTreeMap<u64, Adoption>>,
) -> BootChannels {
    let config: Config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id": "w", "name": "W",
            "provider":"codex","channel":{"id": channel.to_string(), "runtime": "tui"}}],
        "tui_o": {"writer": {"channels": [channel], "late_adopt": true},
            "turn": {"channels": [channel]}}
    }))
    .unwrap();
    let boot = BootChannels::validate(&config).unwrap();
    boot.seeded_for_test(&config, stored).unwrap()
}

fn opening() -> Vec<u8> {
    let at = Utc::now().to_rfc3339();
    [
        codex_line(serde_json::json!({"type": "event_msg", "timestamp": at,
            "payload": {"type": "task_started", "turn_id": "t1"}})),
        codex_line(serde_json::json!({"type": "response_item", "timestamp": at,
            "payload": {"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "hi"}]}})),
    ]
    .concat()
}

fn prompted(session: &str) -> Vec<u8> {
    [metadata(session), opening()].concat()
}

struct Takeover {
    harness: Harness,
    io: Arc<TestIo>,
    ready: Arc<Readiness>,
    tasks: Hosts,
    _reserved: test_override::ChannelsGuard,
}

async fn hosted_over_old(channel: u64) -> Takeover {
    let harness = fresh_on(channel);
    harness.gate.acquired();
    let reserved = reserve(channel);
    p5::set_test_root(Some(harness._runtime.path()));
    let old = [prompted("s-codex"), answer("msg_0", "old answer")].concat();
    let (old, _) = rollout(&harness, "rollout-old.jsonl", &old);
    bind_late(channel, &old);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    io.late_enabled.store(true, Ordering::SeqCst);
    let tasks = start_codex(&harness, &io, &ready);
    polls(3).await;
    assert_eq!(
        adoption(channel),
        Adoption::Deferred,
        "the old rollout is still open"
    );
    assert!(!harness.store.has_channel_dir(channel));
    Takeover {
        harness,
        io,
        ready,
        tasks,
        _reserved: reserved,
    }
}

fn init_sources(harness: &Harness, channel: u64) -> Vec<(SourceId, u64)> {
    let init = harness.store.read_init(channel).unwrap().unwrap();
    assert_eq!(init.initial_anchor, 0);
    (init.sources.into_iter())
        .map(|source| (source.source_id, source.delivery_start))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_takeover_cut_off_before_its_era_seal_recovers_its_store_on_the_next_start() {
    use crate::services::tui_o::store::{InitOrigin, fault};
    const CODEX: u64 = 61_823;
    let Takeover {
        harness,
        io,
        tasks,
        _reserved,
        ..
    } = hosted_over_old(CODEX).await;
    let era_file = harness._runtime.path().join("o_store").join("o_era");
    let cut = fault::plant(
        &era_file,
        fault::Step::Write,
        std::io::ErrorKind::Other,
        None,
    );
    let (path, source) = rollout(&harness, "rollout-new.jsonl", &prompted("s-codex"));
    bind_late(CODEX, &path);
    polls(3).await;
    drop(cut);
    assert_eq!(adoption(CODEX), Adoption::Held, "{:?}", io.alarms.halted());
    assert!(harness.store.read_era().unwrap().is_none());
    let origin = harness.store.read_init_origin(CODEX).unwrap();
    assert_eq!(origin, InitOrigin::LateCodexTakeover);
    abort(tasks);
    drop(_reserved);
    polls(1).await;

    let _rebooted = rebooted(CODEX, harness._runtime.path());
    assert_eq!(adoption(CODEX), Adoption::Committed);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let _tasks = start_codex(&harness, &io, &ready);
    polls(3).await;
    assert!(ready.is_ready(CODEX), "{:?}", io.alarms.halted());
    let era = harness.store.read_era().unwrap().unwrap();
    assert_eq!(era.initial_channels, [CODEX]);
    assert_eq!(init_sources(&harness, CODEX), [(source, 0)]);
    assert!(
        !io.calls().contains(&("facts", CODEX)) && !io.calls().contains(&("adopted", CODEX)),
        "the start recovers the store, it does not activate again"
    );
    append(&path, &answer("msg_1", "the answer"));
    polls(3).await;
    assert_eq!(
        harness.port.posts(),
        ["the answer"],
        "{:?}",
        io.alarms.halted()
    );
}

fn confirm_fresh(harness: &Harness) {
    let channel = harness.channel_id;
    let confirmed = crate::services::chat::turn_retirement::confirm_at_boot(
        &crate::domain::provider::ProviderKind::Codex,
        Some(&crate::services::tui_o::shadow::tap::TuiOConfig::default()),
    );
    assert!(confirmed.contains(&channel));
    drop(crate::services::tui_o::turn_mode::TestConfirmation::confirmed(channel));
}

#[tokio::test(start_paused = true)]
async fn unbound_codex_confirms_turns_or_reports_a_failed_era_seal() {
    use crate::services::tui_o::store::fault;
    for (channel, fail) in [(61_825, false), (61_826, true)] {
        let harness = fresh_on(channel);
        harness.gate.acquired();
        let _reserved = reserve(channel);
        p5::set_test_root(Some(harness._runtime.path()));
        let era = harness._runtime.path().join("o_store/o_era");
        let _cut =
            fail.then(|| fault::plant(&era, fault::Step::Write, std::io::ErrorKind::Other, None));
        let io = TestIo::for_late_adoption(&harness);
        let tasks = start_codex(&harness, &io, &Arc::default());
        polls(3).await;
        if fail {
            assert_eq!(adoption(channel), Adoption::Held);
            assert_eq!(io.alarms.halted().len(), 1);
        } else {
            assert_eq!(adoption(channel), Adoption::Committed);
            assert!(init_sources(&harness, channel).is_empty());
            confirm_fresh(&harness);
        }
        abort(tasks);
    }
}

#[tokio::test(start_paused = true)]
async fn an_old_rollout_legacy_left_quiet_is_taken_at_its_end_after_the_stall() {
    const CODEX: u64 = 61_824;
    let Takeover {
        harness,
        io,
        tasks: _tasks,
        _reserved,
        ..
    } = hosted_over_old(CODEX).await;
    let old = harness._runtime.path().join("rollout-old.jsonl");
    append(
        &old,
        &codex_line(
            serde_json::json!({"type": "event_msg", "timestamp": Utc::now(),
            "payload": {"type": "task_complete", "turn_id": "t1"}}),
        ),
    );
    polls(3).await;
    assert_eq!(
        adoption(CODEX),
        Adoption::Committed,
        "{:?}",
        io.alarms.halted()
    );
    let len = std::fs::metadata(&old).unwrap().len();
    let starts: Vec<u64> = (init_sources(&harness, CODEX).into_iter())
        .map(|(_, start)| start)
        .collect();
    assert_eq!(starts, [len]);
    assert!(harness.port.posts().is_empty());
    confirm_fresh(&harness);
    append(&old, &answer("msg_1", "after the takeover"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["after the takeover"]);
}

#[tokio::test(start_paused = true)]
async fn codex_takeover_reports_the_final_refusal_instead_of_the_wait() {
    const CODEX: u64 = 61_828;
    let Takeover {
        harness,
        io,
        tasks,
        _reserved,
        ..
    } = hosted_over_old(CODEX).await;
    let candidate =
        cutover::with_boot_channels(|boot| boot?.output_candidate_for_test(CODEX)).unwrap();
    assert!(candidate.late_adoption_reason().is_some());
    *io.facts.lock().unwrap() = Ok(ActivationFacts {
        runner_sessions: 1,
        ..Default::default()
    });
    let old = harness._runtime.path().join("rollout-old.jsonl");
    append(
        &old,
        &codex_line(
            serde_json::json!({"type":"event_msg", "timestamp": Utc::now(),
        "payload": {"type":"task_complete", "turn_id":"t1"}}),
        ),
    );
    polls(3).await;
    assert_eq!(candidate.peek(), Adoption::Released);
    assert_eq!(
        candidate.late_adoption_reason(),
        Some("sessions on another node")
    );
    assert!(!harness.store.has_channel_dir(CODEX));
    abort(tasks);
}

#[tokio::test(start_paused = true)]
async fn a_clear_in_progress_holds_codex_takeover_until_it_ends() {
    use tokio::time::{Instant, timeout};

    const CODEX: u64 = 61_827;
    let Takeover {
        harness,
        io,
        ready,
        tasks,
        _reserved,
    } = hosted_over_old(CODEX).await;
    let clear = cutover::pause_codex_first(CODEX).unwrap();
    let (path, source) = rollout(&harness, "rollout-new.jsonl", &prompted("s-codex"));
    bind_late(CODEX, &path);
    polls(3).await;
    assert_eq!(adoption(CODEX), Adoption::Deferred);
    assert!(!harness.store.has_channel_dir(CODEX));
    assert!(harness.port.posts().is_empty());
    let (resumed, publish) = ready.pause_publication_for_test(CODEX);
    let cleared = Instant::now();
    drop(clear);
    timeout(WATCHDOG, resumed)
        .await
        .expect("clear completion must wake takeover")
        .unwrap();
    assert_eq!(Instant::now(), cleared);
    publish.send(()).unwrap();
    let halted = io.alarms.halted();
    assert_eq!(adoption(CODEX), Adoption::Committed, "{halted:?}");
    assert_eq!(init_sources(&harness, CODEX), [(source.clone(), 0)]);
    assert!(harness.port.posts().is_empty());
    append(&path, &answer("msg_1", "after clear"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["after clear"]);
    restart_posts_nothing(&harness, tasks, &source).await;
}

#[tokio::test]
async fn fresh_codex_thread_prelaunch_commits_empty_o_init_before_first_key_and_rejects_saved_session_pg()
 {
    use crate::services::session_host::surface_policy::VerifiedSurface;
    use crate::test_support::wait::{WAIT_CAP, poll_within};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (channel, saved) in [(8118531u64, true), (8118532, false)] {
        let parent = 8118530;
        let harness = fresh_on(channel);
        harness.gate.acquired();
        let boot = booted(parent, |_, _| {
            Ok(BTreeMap::from([(parent, Adoption::Pending)]))
        });
        let thread = crate::domain::channel::ChannelInfo::thread_for_test(channel, parent);
        boot.reserve_boot_children(&[(channel, parent)]);
        assert!(boot.resolve_child_for_test(
            channel,
            VerifiedSurface::from_discord_for_test(&thread, CodexTui).unwrap()
        ));
        let _reserved = test_override::force_boot(boot);
        if saved {
            sqlx::query("INSERT INTO sessions(session_key,provider,status,identity_kind,discord_token_hash,channel_id,raw_provider_session_id) VALUES ('previous','codex','disconnected','discord_channel','0123456789abcdef',$1,'previous')")
                .bind(channel.to_string()).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO intake_outbox(target_instance_id,forwarded_by_instance_id,channel_id,user_msg_id,request_owner_id,user_text,turn_kind,agent_id,provider,status) VALUES ('first-fixture','leader',$1,$1,'user','hi','standard','agent','codex','pending')")
            .bind(channel.to_string()).execute(&pool).await.unwrap();
        let io = TestIo::for_late_adoption(&harness);
        *io.intake_pool.lock().unwrap() = Some(pool.clone());
        let tasks = start_codex(&harness, &io, &Arc::default());
        poll_within(
            async || {
                let calls = io.calls();
                let attempts = calls.iter().filter(|c| **c == ("fence", channel)).count();
                if saved && attempts == 1 {
                    drop(cutover::pause_codex_first(channel).unwrap());
                }
                let seeded = harness.store.peek_binding_checkpoint(channel);
                (matches!(seeded, Ok(Some(_))) || saved && attempts > 1)
                    .then_some(())
                    .ok_or_else(|| format!("{seeded:?} {calls:?}"))
            },
            WAIT_CAP,
            "the first init attempt commits or is refused",
        )
        .await
        .unwrap();
        let init = harness.store.read_init(channel).unwrap();
        if saved {
            assert!(init.is_none());
        } else {
            let init = init.unwrap();
            assert_eq!(init.policy_parent, Some(parent));
            assert!(init.sources.is_empty());
            assert_eq!(
                harness.store.peek_binding_checkpoint(channel).unwrap(),
                Some(0)
            );
        }
        abort(tasks);
    }
    pool.close().await;
    db.drop().await;
}
