//! A reserved store-less Claude channel through the real host: a transcript bound after the floor
//! commits before its first output; a moved source rebases on proof the old one was delivered.

use super::super::late_host::Legacy;
use super::*;
use crate::config::Config;
use crate::services::session_host;
use crate::services::tui_o::writer::host::{ManagedWriterHandle, start_managed};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;

const SESSION: &str = "c1a0de00-0000-4000-8000-000000007618";

fn reserve_for(channel: u64, parent: Option<u64>) -> test_override::ChannelsGuard {
    let boot = boot_for(parent.unwrap_or(channel));
    if let Some(parent) = parent {
        use crate::services::session_host::surface_policy::VerifiedSurface;
        let thread = thread_for(channel, parent);
        boot.reserve_boot_children(&[(channel, parent)]);
        assert!(boot.resolve_child_for_test(
            channel,
            VerifiedSurface::from_discord_for_test(&thread, ClaudeTui).unwrap(),
            false
        ));
    }
    assert!(
        boot.output_candidate_for_test(channel)
            .unwrap()
            .late_adopt_origin()
    );
    test_override::force_boot(boot)
}

fn boot_for(selected: u64) -> BootChannels {
    let config: Config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id": "c", "name": "C",
            "channels": {"claude": {"id": selected.to_string(), "runtime": "tui"}}}],
        "tui_o": {"writer": {"channels": [selected], "late_adopt": true},
            "turn": {"channels": [selected]}}
    }))
    .unwrap();
    let pending = |_: &_, _| Ok(BTreeMap::from([(selected, Adoption::Pending)]));
    BootChannels::validate(&config)
        .unwrap()
        .seeded_for_test(&config, pending)
        .unwrap()
}

fn thread_for(channel: u64, parent: u64) -> poise::serenity_prelude::GuildChannel {
    serde_json::from_value(serde_json::json!({
        "id": channel.to_string(), "parent_id": parent.to_string(), "type": 11, "name": "test"
    }))
    .unwrap()
}

fn record(value: serde_json::Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

/// What Claude writes through a first prompt, before any output.
fn prompted() -> Vec<u8> {
    prompt_in(SESSION, "u1")
}

fn prompt_in(session: &str, user_id: &str) -> Vec<u8> {
    [
        record(serde_json::json!({"type": "mode", "mode": "normal", "sessionId": session})),
        record(serde_json::json!({"type": "file-history-snapshot", "messageId": "m"})),
        record(
            serde_json::json!({"type": "user", "sessionId": session, "uuid": user_id,
            "message": {"role": "user", "content": "hi"}}),
        ),
        record(
            serde_json::json!({"type": "attachment", "sessionId": session,
            "attachment": {"type": "skill_listing"}}),
        ),
    ]
    .concat()
}

fn answer(id: &str, text: &str) -> Vec<u8> {
    answer_in(SESSION, id, text)
}

fn answer_in(session: &str, id: &str, text: &str) -> Vec<u8> {
    record(
        serde_json::json!({"type": "assistant", "sessionId": session, "uuid": format!("a-{id}"),
        "apiBlockIndex": 0, "message": {"id": id, "role": "assistant",
        "content": [{"type": "text", "text": text}]}}),
    )
}

fn turn_end() -> Vec<u8> {
    turn_end_in(SESSION)
}

fn turn_end_in(session: &str) -> Vec<u8> {
    record(
        serde_json::json!({"type": "system", "subtype": "turn_duration", "durationMs": 5,
        "sessionId": session}),
    )
}

#[cfg(unix)]
fn closed_reply(session: &str, id: &str, text: &str) -> Vec<u8> {
    [
        prompt_in(session, &format!("u-{id}")),
        answer_in(session, id, text),
        turn_end_in(session),
    ]
    .concat()
}

/// The channel's binding log as the hook writes it: each line one more seq.
struct Binds {
    channel: u64,
    tmux: String,
    lines: Mutex<Vec<u8>>,
    seq: AtomicU64,
}

impl Binds {
    fn new(channel: u64) -> Self {
        Self {
            channel,
            tmux: format!("claude-takeover-fixture-{channel}"),
            lines: Mutex::default(),
            seq: AtomicU64::new(0),
        }
    }

    fn bind(&self, root: &Path, nonce: &str, new: p5::BindingTarget) -> u64 {
        self.append(root, nonce, None, new, p5::BindingCause::Startup)
    }

    fn append(
        &self,
        root: &Path,
        nonce: &str,
        old: Option<SourceId>,
        new: p5::BindingTarget,
        cause: p5::BindingCause,
    ) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let event = p5::BindingEvent {
            seq,
            channel_id: self.channel,
            provider: "claude".into(),
            tmux_session: self.tmux.clone(),
            execution_nonce: Some(nonce.into()),
            old,
            new,
            cause,
            parent_hint: None,
            evidence: p5::BindingEvidence {
                hook_event: (cause == p5::BindingCause::SameSessionVerified)
                    .then(|| "UserPromptSubmit".into()),
                received_at: Utc::now(),
            },
            committed_at: Utc::now(),
        };
        let mut lines = self.lines.lock().unwrap();
        let mut entry = serde_json::to_value(&event).unwrap();
        if cause == p5::BindingCause::SameSessionVerified {
            entry["verified"] = true.into();
        }
        lines.extend(serde_json::to_vec(&entry).unwrap());
        lines.push(b'\n');
        p5_log(root, self.channel, &lines);
        seq
    }

    fn source(&self, root: &Path, nonce: &str, path: &Path) -> SourceId {
        let source = source_id_for(SESSION, path).unwrap();
        self.bind(root, nonce, p5::BindingTarget::Source(source.clone()));
        source
    }
}

struct Reserved {
    harness: Harness,
    io: Arc<TestIo>,
    legacy: Arc<Legacy>,
    binds: Binds,
    host: Option<ManagedWriterHandle>,
    _reserved: test_override::ChannelsGuard,
}

impl Reserved {
    fn start_host(&mut self) {
        assert!(self.host.is_none());
        let readiness = Arc::new(Readiness::default());
        let owned = cutover::boot_ownership()
            .into_iter()
            .filter(|(channel, _, _)| *channel == self.harness.channel_id)
            .collect();
        let mut handles = start_managed(ShadowProvider::Claude, true, owned, || HostParts {
            io: self.io.clone(),
            runtime_root: Some(self.root().to_owned()),
            gate: self.harness.gate.clone(),
            readiness,
        });
        assert_eq!(handles.len(), 1);
        self.host = handles.pop();
    }

    #[cfg(unix)]
    async fn stop_host(&mut self) {
        let host = self.host.take().unwrap();
        host.keep_reservation();
        let stopped = host.stop_and_join().await.unwrap();
        assert_eq!(stopped.channel, self.harness.channel_id);
    }

    fn root(&self) -> &Path {
        self.harness._runtime.path()
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn init(&self) -> Vec<(SourceId, u64)> {
        let channel = self.harness.channel_id;
        let init = self.harness.store.read_init(channel).unwrap().unwrap();
        let origin = self.harness.store.read_init_origin(channel).unwrap();
        assert_eq!(
            origin,
            crate::services::tui_o::store::InitOrigin::LateClaudeTakeover
        );
        (init.sources.into_iter())
            .map(|source| (source.source_id, source.delivery_start))
            .collect()
    }

    #[cfg(unix)]
    fn body_posts(&self) -> Vec<String> {
        self.harness
            .port
            .posts()
            .into_iter()
            .filter(|post| post != "-# ✅ 완료")
            .collect()
    }
}

async fn reserved_for(
    channel: u64,
    parent: Option<u64>,
    before: impl FnOnce(&Harness, &Binds) -> PathBuf,
) -> Reserved {
    reserved_for_with_custody(channel, parent, Custody::Free, before).await
}

async fn reserved_for_with_custody(
    channel: u64,
    parent: Option<u64>,
    custody: Custody,
    before: impl FnOnce(&Harness, &Binds) -> PathBuf,
) -> Reserved {
    let mut fixture = reservation(fresh_on(channel), parent, custody, before);
    fixture.start_host();
    polls(3).await;
    assert_eq!(reserved_adoption(channel), Adoption::Deferred);
    fixture
}

fn reservation(
    harness: Harness,
    parent: Option<u64>,
    custody: Custody,
    before: impl FnOnce(&Harness, &Binds) -> PathBuf,
) -> Reserved {
    let channel = harness.channel_id;
    harness.gate.acquired();
    let reserved = reserve_for(channel, parent);
    p5::set_test_root(Some(harness._runtime.path()));
    let binds = Binds::new(channel);
    let path = before(&harness, &binds);
    let io = TestIo::over(&harness);
    *io.custody.lock().unwrap() = Ok(custody);
    io.late_enabled.store(true, Ordering::SeqCst);
    let legacy = Arc::new(Legacy {
        path,
        frontier: AtomicU64::new(0),
    });
    *io.legacy.lock().unwrap() = Some(legacy.clone());
    Reserved {
        harness,
        io,
        legacy,
        binds,
        host: None,
        _reserved: reserved,
    }
}

fn reserved_adoption(channel: u64) -> Adoption {
    test_override::with_channels(|boot| {
        boot.unwrap()
            .output_candidate_for_test(channel)
            .unwrap()
            .peek()
    })
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn reserved_child_preserves_old_source_offer_but_holds_reused_turn_nonce_on_new_source() {
    use crate::services::tui_o::channel_policy::LegacyRun;
    use crate::services::tui_o::cutover::{
        BodyClaim, BodySend, BodySite, IdentityError, claim_then_send_at,
    };
    use crate::services::tui_o::writer::adoption::LegacyDelivery;
    use crate::services::tui_o::writer::binding::{BindingEvents, ChannelBindingLog};
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

    const CH: u64 = 8_118_134;
    const PARENT: u64 = 8_118_135;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = reserved_for(CH, Some(PARENT), |h, binds| {
        let root = h._runtime.path();
        let old = root.join("old.jsonl");
        std::fs::write(
            &old,
            [prompted(), answer("old", "old answer"), turn_end()].concat(),
        )
        .unwrap();
        binds.source(root, "old-execution", &old);
        old
    })
    .await;
    let candidate =
        test_override::with_channels(|boot| boot.unwrap().output_candidate_for_test(CH).unwrap());
    let binding = ChannelBindingLog::new(CH, ShadowProvider::Claude)
        .binding_events_since(CH, 0)
        .unwrap()
        .remove(0);
    let old = &f.legacy.path;
    let run = LegacyRun {
        binding,
        turn: Some((
            1,
            "start".into(),
            Some(f.binds.tmux.clone()),
            Some(0),
            Some("same-turn".into()),
        )),
        observed_end: old.metadata().unwrap().len(),
        delivery: Some(LegacyDelivery {
            source_path: old.clone(),
            execution_nonce: Some("old-execution".into()),
            owner: CH,
            generation: 1,
        }),
    };
    assert!(candidate.release_child_run_for_test(CH, run.clone()));
    assert!(candidate.retry_child_at_boundary_for_test(&run, 1));
    let launch = PreparedIncarnation::prepare_pinned(
        "claude",
        &f.binds.tmux,
        Some(CH),
        Some(SESSION),
        false,
        Some(f.root().to_owned()),
        (None, cutover::claude_thread::launch_policy(CH)),
    )
    .unwrap();
    session_host::record_tmux_host_marker(&f.binds.tmux);
    std::fs::write(
        session_host::session_temp_path(&f.binds.tmux, "spawn_nonce"),
        &launch.context.execution_nonce,
    )
    .unwrap();
    let body = BodyClaim::tmux(CH, Some(&f.binds.tmux)).for_turn(Some("same-turn"));
    let old_body = body.for_source(old.to_str());
    let new_body = body.for_source(f.root().join("new.jsonl").to_str());
    assert_eq!(old_body.peek(), Ok(false));
    assert_eq!(new_body.peek(), Err(IdentityError::ChildDeliveryHeld));
    assert_eq!(
        claim_then_send_at(BodySite::WatcherStreaming, Some(old_body), || async {
            "old answer"
        })
        .await,
        Ok(BodySend::Sent("old answer"))
    );
    assert_eq!(
        claim_then_send_at(BodySite::WatcherStreaming, Some(new_body), || async {
            panic!("new body escaped")
        })
        .await,
        Err::<BodySend<()>, _>(IdentityError::ChildDeliveryHeld)
    );
    assert_eq!(candidate.sends(), (1, 1));
}

#[cfg(unix)]
async fn seed_resume_row(pool: &sqlx::PgPool, channel: u64, tmux: &str) {
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, claude_session_id) VALUES ($1, 'claude', 'disconnected', 'discord_channel', '0123456789abcdef', $2, $3)")
        .bind(format!("test-node:{tmux}"))
        .bind(channel.to_string())
        .bind(SESSION)
        .execute(pool)
        .await
        .unwrap();
}

#[cfg(unix)]
fn mark_fixture_launch(f: &Reserved, native: &str, resume: bool) -> String {
    fixture_launch(f, native, resume).context.execution_nonce
}

fn fixture_launch(
    f: &Reserved,
    native: &str,
    resume: bool,
) -> crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation {
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
    let policy = cutover::claude_thread::launch_policy(f.binds.channel);
    assert!(policy.is_some());
    let launch = PreparedIncarnation::prepare_pinned(
        "claude",
        &f.binds.tmux,
        Some(f.binds.channel),
        Some(native),
        resume,
        Some(f.root().to_owned()),
        (None, policy),
    )
    .unwrap();
    session_host::record_tmux_host_marker(&f.binds.tmux);
    std::fs::write(
        session_host::session_temp_path(&f.binds.tmux, "spawn_nonce"),
        &launch.context.execution_nonce,
    )
    .unwrap();
    crate::services::tmux_common::write_tmux_runtime_kind_marker(&f.binds.tmux, ClaudeTui).unwrap();
    launch
}

#[cfg(unix)]
fn verify_fixture_launch(f: &Reserved, source: &SourceId, nonce: &str) {
    f.binds.append(
        f.root(),
        nonce,
        Some(source.clone()),
        p5::BindingTarget::Source(source.clone()),
        p5::BindingCause::SameSessionVerified,
    );
}

#[cfg(unix)]
#[tokio::test]
async fn protected_thread_restart_needs_no_receipts_for_closed_legacy_sources_pg() {
    const CH: u64 = 8_118_138;
    const PARENT: u64 = 8_118_139;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    exercise_protected_thread_restart(&pool, CH, PARENT, p5::BindingCause::Startup).await;
    exercise_protected_thread_restart(&pool, CH + 20, PARENT, p5::BindingCause::Clear).await;
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
async fn exercise_protected_thread_restart(
    pool: &sqlx::PgPool,
    channel: u64,
    parent: u64,
    successor: p5::BindingCause,
) {
    use crate::services::tui_o::cutover::{
        BodyClaim,
        intake_route::{IntakeRoute, route_for_placement},
    };

    const NEXT_SESSION: &str = "c1a0de00-0000-4000-8000-000000007620";
    seed_resume_row(pool, channel, &Binds::new(channel).tmux).await;
    tokio::time::pause();
    let mut f = reserved_for(channel, Some(parent), |h, binds| {
        let root = h._runtime.path();
        for (name, nonce) in [("old-A", "old-a"), ("old-B", "old-b")] {
            let path = root.join(name);
            std::fs::write(&path, closed_reply(SESSION, name, "already handled")).unwrap();
            binds.source(root, nonce, &path);
        }
        root.join("old-B")
    })
    .await;
    *f.io.custody.lock().unwrap() = Ok(Custody::Active);
    let nonce = mark_fixture_launch(&f, SESSION, false);
    let path = f.file("new-C", &closed_reply(SESSION, "new-C", "only C"));
    let source = f.binds.source(f.root(), &nonce, &path);
    verify_fixture_launch(&f, &source, &nonce);
    f.stop_host().await;
    assert!(f.harness.store.read_init(channel).unwrap().is_none());
    assert!(f.harness.port.posts().is_empty());

    let successor_nonce = if successor == p5::BindingCause::Clear {
        nonce
    } else {
        mark_fixture_launch(&f, NEXT_SESSION, false)
    };
    let next = f.file("new-D", &closed_reply(NEXT_SESSION, "new-D", "only D"));
    let next = source_id_for(NEXT_SESSION, &next).unwrap();
    f.binds.append(
        f.root(),
        &successor_nonce,
        Some(source.clone()),
        p5::BindingTarget::Source(next.clone()),
        successor,
    );
    verify_fixture_launch(&f, &next, &successor_nonce);
    let boot = boot_for(parent);
    boot.reserve_boot_children(&[(channel, parent)]);
    let _restored = test_override::force_boot(boot);
    cutover::claude_thread::record_restored(&thread_for(channel, parent), &f.binds.tmux);
    assert_eq!(
        route_for_placement("claude", channel),
        IntakeRoute::Unselected
    );
    *f.io.custody.lock().unwrap() = Ok(Custody::Free);
    *f.io.intake_pool.lock().unwrap() = Some(pool.clone());
    f.start_host();
    tokio::time::resume();
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        while f.body_posts().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the protected new answer must not wait for closed Legacy receipts");
    assert_eq!(f.init(), [(source, 0), (next, 0)]);
    assert_eq!(f.body_posts(), ["only C", "only D"]);
    assert_eq!(
        BodyClaim::tmux(channel, Some(&f.binds.tmux)).peek(),
        Ok(true)
    );
    f.stop_host().await;
}

#[cfg(unix)]
#[tokio::test]
async fn protected_child_adopts_the_verified_session_after_clear_with_a_missing_saved_source_pg() {
    use crate::services::tui_o::cutover::{BodyClaim, IdentityError};
    use crate::services::tui_prompt_dedupe::binding_events::{CauseSource, HookSignal, Proposal};

    const CH: u64 = 8_118_270;
    const PARENT: u64 = 8_118_271;
    const CURRENT: &str = "c1a0de00-0000-4000-8000-000000007627";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_resume_row(&pool, CH, &Binds::new(CH).tmux).await;
    tokio::time::pause();
    let mut f = reserved_for(CH, Some(PARENT), |h, _| {
        h._runtime.path().join("legacy.jsonl")
    })
    .await;
    f.stop_host().await;
    mark_fixture_launch(&f, SESSION, false);
    let project = f.root().join("project");
    std::fs::create_dir(&project).unwrap();
    let saved = project.join(format!("{SESSION}.jsonl"));
    let current = project.join(format!("{CURRENT}.jsonl"));
    let launch = Proposal {
        channel_id: CH,
        provider: "claude",
        tmux_session: &f.binds.tmux,
        session_id: Some(SESSION),
        path: saved.to_str().unwrap(),
        replaced: None,
        cause: CauseSource::Launch,
        hook: None,
    };
    assert_eq!(p5::record_source(&launch).unwrap(), p5::Committed::Appended);
    let tmux = f.binds.tmux.clone();
    let claim = BodyClaim::tmux(CH, Some(&tmux));
    assert_eq!(claim.peek(), Err(IdentityError::ChildDeliveryHeld));

    let hook = HookSignal::from_payload_for_test(
        "session_start",
        &serde_json::json!({"source": "clear", "transcript_path": current}),
    );
    let observed = Proposal {
        session_id: Some(CURRENT),
        path: current.to_str().unwrap(),
        cause: CauseSource::Hook(p5::BindingCause::Clear),
        hook: Some(&hook),
        ..launch
    };
    assert_eq!(
        p5::record_pending(&observed).unwrap(),
        p5::PendingRecord::Recorded
    );
    std::fs::write(
        &current,
        closed_reply(CURRENT, "current", "answer after clear"),
    )
    .unwrap();
    let source = source_id_for(CURRENT, &current).unwrap();
    assert_eq!(
        p5::record_verified(&observed, &source).unwrap(),
        p5::Committed::Appended
    );
    assert!(!saved.exists());

    *f.io.intake_pool.lock().unwrap() = Some(pool.clone());
    f.start_host();
    tokio::time::resume();
    let posted = tokio::time::timeout(std::time::Duration::from_secs(12), async {
        while f.body_posts().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        posted.is_ok(),
        "the verified current answer stayed held: {:?}",
        claim.peek()
    );
    assert_eq!(f.init(), [(source, 0)]);
    assert_eq!(f.body_posts(), ["answer after clear"]);
    assert_eq!(claim.peek(), Ok(true));
    f.stop_host().await;
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn protected_pending_replaced_by_a_verified_launch_releases_only_an_absent_source_pg() {
    const CHANNEL: u64 = 8_118_260;
    const PARENT: u64 = 8_118_261;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    exercise_replaced_pending(&pool, CHANNEL, PARENT, false).await;
    exercise_replaced_pending(&pool, CHANNEL + 2, PARENT, true).await;
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
async fn exercise_replaced_pending(pool: &sqlx::PgPool, channel: u64, parent: u64, old_body: bool) {
    use crate::services::tui_o::cutover::{
        BodyClaim, BodySend, BodySite, IdentityError, claim_then_send_at,
        intake_route::{IntakeRoute, route_for_placement},
    };
    use crate::services::tui_o::writer::{
        binding::BindingEvents, late_adopt::thread_plan_for_test,
    };

    const NEXT: &str = "c1a0de00-0000-4000-8000-000000007621";
    seed_resume_row(pool, channel, &Binds::new(channel).tmux).await;
    tokio::time::pause();
    let mut f = reserved_for(channel, Some(parent), |h, binds| {
        let root = h._runtime.path();
        let path = root.join("legacy.jsonl");
        std::fs::write(&path, closed_reply(SESSION, "legacy", "already handled")).unwrap();
        binds.source(root, "legacy", &path);
        path
    })
    .await;
    f.stop_host().await;
    let project = f.root().join("project");
    std::fs::create_dir(&project).unwrap();
    let abandoned = project.join(format!("{SESSION}.jsonl"));
    let old_nonce = mark_fixture_launch(&f, SESSION, false);
    let pending = |native: &str, path: &Path| p5::BindingTarget::Pending {
        payload_session_id: native.into(),
        payload_transcript_path: Some(path.to_str().unwrap().into()),
    };
    f.binds
        .bind(f.root(), &old_nonce, pending(SESSION, &abandoned));
    if old_body {
        std::fs::write(&abandoned, closed_reply(SESSION, "C", "still owed")).unwrap();
    }

    let next_nonce = mark_fixture_launch(&f, NEXT, false);
    let next = project.join(format!("{NEXT}.jsonl"));
    let next_seq = f.binds.bind(f.root(), &next_nonce, pending(NEXT, &next));
    std::fs::write(
        &next,
        record(serde_json::json!({"type": "mode", "mode": "normal", "sessionId": NEXT})),
    )
    .unwrap();
    let source = source_id_for(NEXT, &next).unwrap();
    f.binds.append(
        f.root(),
        &next_nonce,
        None,
        p5::BindingTarget::Resolved {
            pending_seq: next_seq,
            source: source.clone(),
        },
        p5::BindingCause::SameSessionVerified,
    );

    assert_eq!(
        route_for_placement("claude", channel),
        IntakeRoute::Unselected
    );
    let tmux = f.binds.tmux.clone();
    let body = BodyClaim::tmux(channel, Some(&tmux));
    let legacy_posts = std::cell::Cell::new(0);
    let send = || async { legacy_posts.set(legacy_posts.get() + 1) };
    assert_eq!(
        claim_then_send_at(BodySite::WatcherStreaming, Some(body), send).await,
        Err(IdentityError::ChildDeliveryHeld)
    );
    append(&next, &closed_reply(NEXT, "D", "only D"));
    if old_body {
        let log = f.io.bindings(channel, ShadowProvider::Claude);
        let events = log.binding_events_since(channel, 0).unwrap();
        assert!(thread_plan_for_test(&events, parent).is_none());
    }
    *f.io.intake_pool.lock().unwrap() = Some(pool.clone());
    f.start_host();
    tokio::time::resume();
    let posted = tokio::time::timeout(
        std::time::Duration::from_secs(if old_body { 3 } else { 12 }),
        async {
            while f.body_posts().is_empty() {
                tokio::task::yield_now().await;
            }
        },
    )
    .await;
    if old_body {
        assert!(posted.is_err(), "an existing unverified C must still hold");
        assert!(f.harness.store.read_init(channel).unwrap().is_none());
        assert_eq!(body.peek(), Err(IdentityError::ChildDeliveryHeld));
    } else {
        posted.expect("the verified next input must outlive the replaced source-less launch");
        assert_eq!(f.init(), [(source, 0)]);
        assert_eq!(f.body_posts(), ["only D"]);
        assert_eq!(
            claim_then_send_at(BodySite::WatcherStreaming, Some(body), send).await,
            Ok(BodySend::OwnedByO)
        );
    }
    assert_eq!(legacy_posts.get(), 0);
    f.stop_host().await;
}

#[tokio::test(start_paused = true)]
async fn first_claude_thread_answer_before_pending_restore() {
    first_thread_answer(FirstTurnOrder::AnswerFirst).await;
}

#[tokio::test(start_paused = true)]
async fn first_claude_thread_answer_after_pending_restore() {
    first_thread_answer(FirstTurnOrder::RestoreFirst).await;
}

#[tokio::test(start_paused = true)]
async fn first_claude_thread_answer_survives_a_blocked_intake_fence() {
    first_thread_answer(FirstTurnOrder::FenceBlocked).await;
}

enum FirstTurnOrder {
    AnswerFirst,
    RestoreFirst,
    FenceBlocked,
}

async fn first_thread_answer(order: FirstTurnOrder) {
    use crate::services::claude::{emit_claude_tui_watcher_handoff, tui_session_launch};
    use crate::services::discord::inflight;
    use crate::services::discord::turn_bridge::terminal_outcome_delivery::{
        delivery_epilogue_test_support::{
            DRIVER_BODY, DRIVER_CHANNEL_ID as CH, DRIVER_TMUX_SESSION as TMUX, ReplaceBehaviour,
            TerminalDeliveryDriver,
        },
        rowless_receipt_test_support::{run, run_postlude},
    };
    use crate::services::observability::metrics;
    use crate::services::provider::ProviderKind;
    use crate::services::tui_prompt_dedupe::{evict_dead_tmux_mirror, pending};
    use tokio::time::{Instant, timeout};

    let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
    evict_dead_tmux_mirror(TMUX);
    let mut f = reservation(
        Harness::before_adoption(CH),
        Some(CH + 9),
        Custody::Row,
        |h, _| {
            h._runtime
                .path()
                .join("project")
                .join(format!("{SESSION}.jsonl"))
        },
    );
    f.binds.tmux = TMUX.into();
    let (started, ready) = tokio::sync::oneshot::channel();
    *f.io.on_facts.lock().unwrap() = Some(Box::new(move || started.send(()).unwrap()));
    f.start_host();
    let limit = Duration::from_secs(3);
    timeout(limit, ready).await.unwrap().unwrap();
    assert_eq!(reserved_adoption(CH), Adoption::Deferred);
    tui_session_launch::install_claude_thread_writer_policy_for_test();
    let launch = fixture_launch(&f, SESSION, false);
    let path = &f.legacy.path;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    assert!(tui_session_launch::register_reserved_thread_launch(
        Some(CH),
        TMUX,
        &launch,
        (SESSION, path)
    ));
    assert!(p5::pending_seq(CH, TMUX, SESSION).is_some());
    let post = Arc::new(tokio::sync::Notify::new());
    let posted = post.clone();
    *f.harness.port.on_post.lock().unwrap() = Some(Box::new(move || posted.notify_one()));
    let start = Instant::now();
    std::fs::write(path, prompted()).unwrap();
    if matches!(order, FirstTurnOrder::FenceBlocked) {
        *f.io.fence_error.lock().unwrap() = Some("intake unavailable".into());
    }
    if matches!(order, FirstTurnOrder::RestoreFirst) {
        let (written, init) = tokio::sync::oneshot::channel();
        test_hook::set(CH, Step::AfterWrite, move || {
            written.send(()).unwrap();
            Ok(())
        });
        let launch = pending::LaunchTranscript {
            session_id: SESSION.into(),
            transcript: path.clone(),
        };
        pending::restore_claude_pane(TMUX, CH, Some(launch), |_, _| unreachable!());
        timeout(limit, init).await.unwrap().unwrap();
        assert_eq!(reserved_adoption(CH), Adoption::Committed);
    }
    append(path, &answer("m1", DRIVER_BODY));
    append(path, &turn_end());
    let (sender, _rx) = std::sync::mpsc::channel();
    emit_claude_tui_watcher_handoff(&sender, path.to_str().unwrap(), TMUX, path);
    assert!(start.elapsed() < limit);
    if !matches!(order, FirstTurnOrder::RestoreFirst) {
        assert_eq!(reserved_adoption(CH), Adoption::Deferred);
    }
    if matches!(order, FirstTurnOrder::FenceBlocked) {
        std::fs::write(session_host::session_temp_path(TMUX, "spawn_nonce"), "").unwrap();
        assert_eq!(
            cutover::BodyClaim::tmux(CH, Some(TMUX)).peek(),
            Err(cutover::IdentityError::ChildDeliveryHeld)
        );
    }
    let row = &mut driver.inflight;
    row.runtime_kind = Some(ClaudeTui);
    row.output_path = Some(path.display().to_string());
    row.session_id = Some(SESSION.into());
    row.turn_start_offset = Some(0);
    row.full_response = DRIVER_BODY.into();
    inflight::save_inflight_state(row).unwrap();
    let leaks = || {
        metrics::snapshot()
            .iter()
            .filter(|row| row.channel_id == CH && row.provider == "claude")
            .map(|row| row.relay_uncommitted_inflight_cleared)
            .sum::<u64>()
    };
    let before = leaks();
    let (ctx, state) = driver.parts();
    let completion = async {
        let output = run(ctx, state).await;
        run_postlude(&driver, output, false, false).await;
    };
    tokio::pin!(completion);
    if matches!(order, FirstTurnOrder::FenceBlocked) {
        let (attempted, fence) = tokio::sync::oneshot::channel();
        test_hook::set(CH, Step::BeforeFence, move || {
            attempted.send(()).unwrap();
            Ok(())
        });
        tokio::select! {
            biased;
            () = &mut completion => panic!("held answer settled before writer admission"),
            result = timeout(limit, fence) => result.unwrap().unwrap(),
        }
        let held = inflight::load_inflight_state(&ProviderKind::Claude, CH).unwrap();
        assert_eq!(held.full_response, DRIVER_BODY);
        assert_eq!(leaks(), before);
        assert!(f.body_posts().is_empty());
        *f.io.fence_error.lock().unwrap() = None;
    }
    completion.await;
    assert_eq!(
        leaks(),
        before,
        "uncommitted first answer cleared, binding = {:?}",
        p5::binding_events_since(CH, 0)
            .unwrap()
            .last()
            .map(|event| &event.new)
    );
    timeout(limit, post.notified()).await.unwrap();
    assert_eq!(f.init(), [(source_id_for(SESSION, path).unwrap(), 0)]);
    assert_eq!(f.body_posts(), [DRIVER_BODY]);
    assert_eq!(driver.completed_publications(), 0);
    assert!(inflight::load_inflight_state(&ProviderKind::Claude, CH).is_none());
    let mut next = driver.inflight.clone();
    next.user_msg_id += 1;
    next.turn_nonce = Some("next-input".into());
    inflight::save_inflight_state_create_new(&next).unwrap();
    f.stop_host().await;
    evict_dead_tmux_mirror(TMUX);
    p5::set_test_root(None);
}

/// A reserved Claude thread registers its pane before first input so hooks can run and the
/// writer has a verified source. Unreserved threads wait for rehydration.
#[cfg(unix)]
#[test]
fn a_reserved_thread_launch_registers_its_pane_before_the_first_input() {
    use crate::services::claude::tui_session_launch::{
        install_claude_thread_writer_policy_for_test, register_reserved_thread_launch,
    };
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
    use crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session;

    const CH: u64 = 8_118_190;
    const PARENT: u64 = 8_118_191;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    p5::set_test_root(Some(dir.path()));
    let _policy = reserve_for(CH, Some(PARENT));
    // As the thread's writer host leaves it before its first source.
    assert!(test_override::with_channels(|boot| {
        let candidate = boot.unwrap().output_candidate_for_test(CH).unwrap();
        candidate.defer_for_test(CH)
    }));
    install_claude_thread_writer_policy_for_test();
    let transcript = dir.path().join(format!("{SESSION}.jsonl"));
    std::fs::write(
        &transcript,
        record(serde_json::json!({"type": "mode", "sessionId": SESSION})),
    )
    .unwrap();
    let mut seen = Vec::new();
    for channel in [CH, CH + 2] {
        let tmux = format!("claude-launch-fixture-{channel}");
        let policy = cutover::claude_thread::launch_policy(channel);
        let launch = PreparedIncarnation::prepare_pinned(
            "claude",
            &tmux,
            Some(channel),
            Some(SESSION),
            false,
            Some(dir.path().to_owned()),
            (None, policy.clone()),
        )
        .unwrap();
        let marker = session_host::session_temp_path(&tmux, "spawn_nonce");
        std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(&marker, &launch.context.execution_nonce).unwrap();
        let before = runtime_binding_for_tmux_session(&tmux).is_some();
        let registered =
            register_reserved_thread_launch(Some(channel), &tmux, &launch, (SESSION, &transcript));
        let bound = runtime_binding_for_tmux_session(&tmux).and_then(|bound| bound.session_id);
        seen.push((policy.is_some(), before, registered, bound));
    }
    p5::set_test_root(None);
    assert_eq!(
        seen,
        [
            (true, false, true, Some(SESSION.to_owned())),
            (false, false, false, None),
        ],
        "only the reserved thread's pane is registered, and before any hook or rehydrate pass"
    );
}

/// Legacy as a restart finds a bound session: its pane ended or live, delivered through `delivered`.
#[cfg(unix)]
struct Settled {
    path: PathBuf,
    ended: std::sync::atomic::AtomicBool,
    delivered: AtomicU64,
}

#[cfg(unix)]
impl crate::services::tui_o::writer::adoption::LegacyView for Settled {
    fn started(&self) -> bool {
        true
    }

    fn cursor(&self, tmux: &str) -> crate::services::tui_o::writer::adoption::LegacyCursor {
        self.late_cursor(tmux).unwrap()
    }

    fn late_cursor(
        &self,
        _: &str,
    ) -> Result<crate::services::tui_o::writer::adoption::LegacyCursor, String> {
        use crate::services::tui_o::writer::adoption::LegacyCursor;
        Ok(match self.ended.load(Ordering::SeqCst) {
            true => LegacyCursor::NoPane,
            false => LegacyCursor::Bound {
                path: self.path.clone(),
                offset: std::fs::metadata(&self.path).map_or(0, |meta| meta.len()),
            },
        })
    }

    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        Some(self.delivered.load(Ordering::SeqCst))
    }

    fn tail_running(&self, _: &str) -> bool {
        false
    }
}

/// A reserved Herdr Claude root over a binding log `history` wrote, with its host started. Legacy's
/// session on the bound source ended after delivering all of it unless `setup` says otherwise.
#[cfg(unix)]
async fn prelaunched(
    channel: u64,
    history: impl FnOnce(&Path, &Binds) -> Option<SourceId>,
    setup: impl FnOnce(&Arc<TestIo>, &Arc<crate::services::tui_o::ownership::OwnershipGate>, &Settled),
) -> (Reserved, impl Drop, Option<SourceId>, Arc<Settled>) {
    let hosts = crate::config::session_hosts::force_for_test(None, &[(channel, "local")]);
    let harness = fresh_on(channel);
    harness.gate.acquired();
    let reserved = reserve_for(channel, None);
    p5::set_test_root(Some(harness._runtime.path()));
    let binds = Binds::new(channel);
    let old = history(harness._runtime.path(), &binds);
    let io = TestIo::over(&harness);
    io.late_enabled.store(true, Ordering::SeqCst);
    let path = harness._runtime.path().join("no-legacy.jsonl");
    let legacy_path = old.as_ref().map_or(path.clone(), |old| old.path.clone());
    let eof = std::fs::metadata(&legacy_path).map_or(0, |meta| meta.len());
    let settled = Arc::new(Settled {
        path: legacy_path,
        ended: true.into(),
        delivered: AtomicU64::new(eof),
    });
    setup(&io, &harness.gate, &settled);
    *io.legacy.lock().unwrap() = Some(settled.clone());
    let legacy = Arc::new(Legacy {
        path,
        frontier: AtomicU64::new(0),
    });
    let mut fixture = Reserved {
        harness,
        io,
        legacy,
        binds,
        host: None,
        _reserved: reserved,
    };
    fixture.start_host();
    polls(3).await;
    (fixture, hosts, old, settled)
}

/// A start hook as P5 records it on the channel's pane, waking the writer.
#[cfg(unix)]
fn hooked(channel: u64, session: &str, path: &Path, source: &str) -> p5::Committed {
    let hook = p5::HookSignal::from_payload_for_test(
        "session_start",
        &serde_json::json!({ "source": source }),
    );
    let tmux = Binds::new(channel).tmux;
    let proposal = p5::Proposal {
        channel_id: channel,
        provider: "claude",
        tmux_session: &tmux,
        session_id: Some(session),
        path: path.to_str().unwrap(),
        replaced: None,
        cause: p5::CauseSource::Hook(hook.cause_for_test()),
        hook: Some(&hook),
    };
    p5::record_source(&proposal).unwrap()
}

/// The next launch's start hook, appended to the channel's log.
#[cfg(unix)]
fn launched(f: &Reserved, session: &str, path: &Path, source: &str) {
    let committed = hooked(f.harness.channel_id, session, path, source);
    assert_eq!(committed, p5::Committed::Appended);
}

/// Before any launch: committed, floored at the log's end and seeded there, over Legacy's settled
/// `sources` at their delivered ends; all a Herdr launch's `o_writer_ready` reads of the store.
#[cfg(unix)]
fn assert_prelaunch_init(f: &Reserved, floor: u64, sources: &[(SourceId, u64)]) {
    let (channel, store) = (f.harness.channel_id, &f.harness.store);
    let halted = f.io.alarms.halted();
    assert_eq!(
        reserved_adoption(channel),
        Adoption::Committed,
        "{halted:?}"
    );
    let init = store.read_init(channel).unwrap().unwrap();
    let started: Vec<_> = (init.sources.into_iter())
        .map(|source| (source.source_id, source.delivery_start))
        .collect();
    assert_eq!(
        (started.as_slice(), init.initial_binding_seq),
        (sources, Some(floor))
    );
    let origin = store.read_init_origin(channel).unwrap();
    assert_eq!(origin, crate::services::tui_o::store::InitOrigin::Fresh);
    let era = store.read_era().unwrap().unwrap();
    assert_eq!(era.initial_channels, [channel]);
    assert_eq!(store.peek_binding_checkpoint(channel).unwrap(), Some(floor));
}

/// A new Herdr Claude channel no longer waits for a launch that waits for its writer;
/// the first launch's first output is O's, posted once.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_new_herdr_claude_root_is_ready_before_its_first_launch_and_posts_its_first_output() {
    const CH: u64 = 8_657_001;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (f, _hosts, _, _) = prelaunched(CH, |_, _| None, |_, _, _| ()).await;
    assert_prelaunch_init(&f, 0, &[]);
    let new = f.file("new.jsonl", &prompted());
    launched(&f, SESSION, &new, "startup");
    polls(3).await;
    append(
        &new,
        &[answer("first", "first answer"), turn_end()].concat(),
    );
    polls(3).await;
    assert_eq!(
        f.body_posts(),
        ["first answer"],
        "{:?}",
        f.io.alarms.halted()
    );
}

/// The ended Legacy session of a dead launch's restart starts O at its delivered end, so the resume
/// gate finds O's cursor on it and the resumed session's next answer, only that, posts once.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_herdr_claude_root_restarted_after_ended_legacy_sessions_posts_only_new_output() {
    const CH: u64 = 8_657_002;
    const DEAD: &str = "dead0000-0000-4000-8000-000000008657";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (f, _hosts, old, _) = prelaunched(
        CH,
        |root, binds| {
            let dead = p5::BindingTarget::Pending {
                payload_session_id: DEAD.into(),
                payload_transcript_path: None,
            };
            binds.bind(root, "dead-launch", dead);
            let old = root.join("legacy.jsonl");
            std::fs::write(&old, closed_reply(SESSION, "old", "old answer")).unwrap();
            assert_eq!(
                hooked(CH, SESSION, &old, "startup"),
                p5::Committed::Appended
            );
            Some(source_id_for(SESSION, &old).unwrap())
        },
        |_, _, _| (),
    )
    .await;
    let old = old.unwrap();
    let eof = std::fs::metadata(&old.path).unwrap().len();
    let log = f.io.bindings(CH, ShadowProvider::Claude);
    let floor = log.binding_events_since(CH, 0).unwrap().last().unwrap().seq;
    assert_prelaunch_init(&f, floor, &[(old.clone(), eof)]);
    let cursors = f.harness.store.peek_cursors(CH).unwrap();
    let at = cursors.iter().find(|cursor| cursor.source == old);
    let at = at.map(|cursor| cursor.captured_through);
    assert_eq!(
        at,
        Some(eof),
        "a resume of the ended session finds O's cursor at its end"
    );
    let _ = hooked(CH, SESSION, &old.path, "resume");
    polls(3).await;
    append(&old.path, &closed_reply(SESSION, "new", "new answer"));
    polls(3).await;
    assert_eq!(f.body_posts(), ["new answer"], "{:?}", f.io.alarms.halted());
    assert!(f.io.alarms.halted().is_empty());
}

/// A Legacy session that ended over `legacy` before the restart, torn down by `!clear` or leaving
/// its spawn markers, with `delivered` short of its end, starts O at its end: the first input posts once.
#[cfg(unix)]
async fn restarted_after_a_legacy_clear(ch: u64, legacy: Vec<u8>, clear: bool, delivered: u64) {
    use crate::services::tmux_common::spawn_markers::{
        read_generation_file_mtime_ns, stamp_spawn_markers,
    };
    use crate::services::tui_o::cutover::intake_route;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = Binds::new(ch).tmux;
    let (f, _hosts, old, _) = prelaunched(
        ch,
        |root, _| {
            let old = root.join("legacy.jsonl");
            std::fs::write(&old, &legacy).unwrap();
            assert_eq!(
                hooked(ch, SESSION, &old, "startup"),
                p5::Committed::Appended
            );
            stamp_spawn_markers(&tmux, None).unwrap();
            assert_ne!(read_generation_file_mtime_ns(&tmux), 0);
            if clear {
                crate::services::tmux_common::cleanup_session_temp_files(&tmux);
                assert_eq!(read_generation_file_mtime_ns(&tmux), 0);
            }
            Some(source_id_for(SESSION, &old).unwrap())
        },
        |_, _, settled| settled.delivered.store(delivered, Ordering::SeqCst),
    )
    .await;
    let old = old.unwrap();
    let eof = std::fs::metadata(&old.path).unwrap().len();
    assert_prelaunch_init(&f, 1, &[(old.clone(), eof)]);
    crate::services::tui_o::ownership::gate("claude").acquired();
    let _accepts = intake_route::test_probe::answer_with(|_| true);
    let route = intake_route::route("claude", ch);
    let held = intake_route::transient_placement("claude", ch, &route);
    assert_eq!(held, None, "{route:?}");
    let _ = hooked(ch, SESSION, &old.path, "resume");
    polls(3).await;
    append(&old.path, &closed_reply(SESSION, "new", "new answer"));
    polls(3).await;
    assert_eq!(f.body_posts(), ["new answer"], "{:?}", f.io.alarms.halted());
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_herdr_claude_root_restarted_after_a_legacy_clear_takes_its_first_input() {
    restarted_after_a_legacy_clear(
        8_657_007,
        closed_reply(SESSION, "old", "old answer"),
        true,
        0,
    )
    .await;
}

/// A turn `!clear` cut off before its end record stays open in the transcript for good; the cleared
/// session still starts O at its end instead of holding the prelaunch init forever.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_herdr_claude_root_restarted_after_a_clear_cut_an_open_turn_takes_its_first_input() {
    let open = [prompt_in(SESSION, "u-old"), answer("old", "cut off")].concat();
    restarted_after_a_legacy_clear(8_657_008, open, true, 0).await;
}

/// A session that ended without `!clear` keeps its spawn markers, and its delivered frontier, read off
/// an earlier transcript, ends mid-record short of a quiet tail: it still starts O at its end.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_herdr_claude_root_restarted_after_a_legacy_session_ended_unclear_takes_its_first_input()
{
    let quiet = [closed_reply(SESSION, "old", "old answer"), turn_end()].concat();
    restarted_after_a_legacy_clear(8_657_012, quiet, false, 7).await;
}

/// A Legacy launch that ended before it wrote a transcript, cleared by `!clear` or leaving its spawn
/// markers, leaves a Pending that holds nothing: the root's prelaunch init commits, its input posts.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_dead_legacy_pending_does_not_hold_a_herdr_claude_roots_first_input() {
    dead_pending_restart(8_657_010, true).await;
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_dead_unclear_legacy_pending_does_not_hold_a_herdr_claude_roots_first_input() {
    dead_pending_restart(8_657_013, false).await;
}

#[cfg(unix)]
async fn dead_pending_restart(ch: u64, clear: bool) {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = Binds::new(ch).tmux;
    let (f, _hosts, _, _) = prelaunched(
        ch,
        |root, binds| {
            let dead = p5::BindingTarget::Pending {
                payload_session_id: "dead0000-0000-4000-8000-000000008657".into(),
                payload_transcript_path: None,
            };
            binds.bind(root, "dead-launch", dead);
            crate::services::tmux_common::spawn_markers::stamp_spawn_markers(&tmux, None).unwrap();
            if clear {
                crate::services::tmux_common::cleanup_session_temp_files(&tmux);
            }
            None
        },
        |_, _, _| (),
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    polls(3).await;
    assert_prelaunch_init(&f, 1, &[]);
    let new = f.file("new.jsonl", &prompted());
    launched(&f, SESSION, &new, "startup");
    polls(3).await;
    append(
        &new,
        &[answer("first", "first answer"), turn_end()].concat(),
    );
    polls(3).await;
    assert_eq!(
        f.body_posts(),
        ["first answer"],
        "{:?}",
        f.io.alarms.halted()
    );
}

/// A cleared Legacy Pending whose transcript already holds output is not dead: O neither starts
/// with no source past it nor posts that old output.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_cleared_legacy_pending_with_written_output_holds_a_herdr_claude_roots_first_input() {
    const CH: u64 = 8_657_011;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = Binds::new(CH).tmux;
    let (f, _hosts, _, _) = prelaunched(
        CH,
        |root, binds| {
            let written = root.join("written.jsonl");
            std::fs::write(&written, closed_reply(SESSION, "old", "old answer")).unwrap();
            let pending = p5::BindingTarget::Pending {
                payload_session_id: SESSION.into(),
                payload_transcript_path: Some(written.display().to_string()),
            };
            binds.bind(root, "cleared-launch", pending);
            crate::services::tmux_common::cleanup_session_temp_files(&tmux);
            None
        },
        |_, _, _| (),
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    polls(3).await;
    assert_eq!(reserved_adoption(CH), Adoption::Deferred);
    assert_eq!(f.harness.store.read_init(CH).unwrap(), None);
    assert!(f.body_posts().is_empty());
}

/// A bound output source followed by a bind still pending holds the prelaunch init: the pending
/// launch may still name output, so O neither starts with no source nor skips past it.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_prelaunch_init_waits_on_a_pending_bind_after_bound_output() {
    const CH: u64 = 8_657_009;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (f, _hosts, _, _) = prelaunched(
        CH,
        |root, binds| {
            let old = root.join("legacy.jsonl");
            std::fs::write(&old, closed_reply(SESSION, "old", "old answer")).unwrap();
            let old = binds.source(root, "legacy", &old);
            let pending = p5::BindingTarget::Pending {
                payload_session_id: "9e4d0000-0000-4000-8000-000000008657".into(),
                payload_transcript_path: None,
            };
            binds.bind(root, "pending-launch", pending);
            Some(old)
        },
        |_, _, _| (),
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    polls(3).await;
    assert_eq!(reserved_adoption(CH), Adoption::Deferred);
    assert_eq!(f.harness.store.read_init(CH).unwrap(), None);
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_prelaunch_init_waits_while_legacy_owes_a_bound_sessions_answer() {
    const CH: u64 = 8_657_004;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (f, _hosts, old, _) = prelaunched(
        CH,
        |root, _| {
            let old = root.join("legacy.jsonl");
            std::fs::write(&old, closed_reply(SESSION, "direct", "direct answer")).unwrap();
            assert_eq!(
                hooked(CH, SESSION, &old, "startup"),
                p5::Committed::Appended
            );
            Some(source_id_for(SESSION, &old).unwrap())
        },
        |io, _, settled| {
            settled.ended.store(false, Ordering::SeqCst);
            settled.delivered.store(0, Ordering::SeqCst);
            *io.custody.lock().unwrap() = Ok(Custody::Active);
        },
    )
    .await;
    polls(3).await;
    assert_eq!(reserved_adoption(CH), Adoption::Deferred);
    assert_eq!(f.harness.store.read_init(CH).unwrap(), None);
    let old = old.unwrap();
    let eof = std::fs::metadata(&old.path).unwrap().len();
    *f.io.custody.lock().unwrap() = Ok(Custody::Free);
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    polls(3).await;
    assert_prelaunch_init(&f, 1, &[(old.clone(), eof)]);
    assert!(f.body_posts().is_empty(), "{:?}", f.io.alarms.halted());
    let _ = hooked(CH, SESSION, &old.path, "resume");
    polls(3).await;
    append(&old.path, &closed_reply(SESSION, "new", "new answer"));
    polls(3).await;
    assert_eq!(f.body_posts(), ["new answer"], "{:?}", f.io.alarms.halted());
}

/// A gateway epoch that changed while the prelaunch fence was read voids its blocker: nothing is
/// released to Legacy on it until a fenced read under one epoch finds the blocker again.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_prelaunch_blocker_read_across_a_gateway_epoch_change_releases_nothing() {
    const CH: u64 = 8_657_005;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (f, _hosts, _, _) = prelaunched(
        CH,
        |_, _| None,
        |io, gate, _| {
            *io.facts.lock().unwrap() = Ok(ActivationFacts {
                node_override: Some("stale-node".into()),
                ..ActivationFacts::default()
            });
            let gate = gate.clone();
            *io.on_facts.lock().unwrap() = Some(Box::new(move || {
                gate.uncertain();
                gate.reacquired();
            }));
        },
    )
    .await;
    assert_eq!(reserved_adoption(CH), Adoption::Deferred);
    assert_eq!(f.harness.store.read_init(CH).unwrap(), None);
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    assert_eq!(reserved_adoption(CH), Adoption::Released);
}

/// A bind naming as old a source the log never bound is not a settled prelaunch predecessor:
/// its missing cursor still halts the writer instead of being skipped.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_prelaunch_writer_halts_on_an_old_source_the_log_never_bound() {
    const CH: u64 = 8_657_006;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (f, _hosts, _, _) = prelaunched(CH, |_, _| None, |_, _, _| ()).await;
    assert_prelaunch_init(&f, 0, &[]);
    const GONE: &str = "90e00000-0000-4000-8000-000000008657";
    let unbound = f.file("unbound.jsonl", &closed_reply(GONE, "u", "unbound answer"));
    let new = f.file("new.jsonl", &prompted());
    let hook = p5::HookSignal::from_payload_for_test(
        "session_start",
        &serde_json::json!({ "source": "startup" }),
    );
    let proposal = p5::Proposal {
        channel_id: CH,
        provider: "claude",
        tmux_session: &f.binds.tmux,
        session_id: Some(SESSION),
        path: new.to_str().unwrap(),
        replaced: Some((unbound.to_str().unwrap(), Some(GONE))),
        cause: p5::CauseSource::Hook(hook.cause_for_test()),
        hook: Some(&hook),
    };
    assert_eq!(
        p5::record_source(&proposal).unwrap(),
        p5::Committed::Appended
    );
    let log = f.io.bindings(CH, ShadowProvider::Claude);
    let event = log.binding_events_since(CH, 0).unwrap().pop().unwrap();
    let names = matches!(&event.record, BindingRecord::Bound { old: Some(old), .. }
        if old.path == unbound);
    assert!(
        names,
        "the launch's bind names the replaced file as old: {event:?}"
    );
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    polls(3).await;
    let halted = f.io.alarms.halted();
    assert!(
        halted
            .iter()
            .any(|(_, detail)| detail.contains("never read")),
        "{halted:?}"
    );
    assert!(f.body_posts().is_empty());
}

/// Until its prelaunch init a reserved Herdr Claude root's Claude input waits for the writer of a
/// gateway owner instead of running on Legacy; a lost gateway, Codex or no Herdr does not hold it.
#[cfg(unix)]
#[tokio::test]
async fn a_prelaunch_root_holds_its_input_for_its_writer() {
    use crate::services::cluster::intake_router_hook::TransientIntake;
    use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
    const CH: u64 = 8_657_003;
    // The shared environment lock serializes this test's turns of the process's Claude gate.
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _boot = reserve_for(CH, None);
    let hosts = crate::config::session_hosts::force_for_test(None, &[(CH, "local")]);
    let route = intake_route::route("claude", CH);
    assert!(matches!(&route, IntakeRoute::Hold(_)), "{route:?}");
    let gate = crate::services::tui_o::ownership::gate("claude");
    gate.lost();
    assert_eq!(
        intake_route::transient_placement("claude", CH, &route),
        None
    );
    gate.acquired();
    let reason = intake_route::transient_placement("claude", CH, &route);
    assert_eq!(reason, Some(TransientIntake::WriterStarting));
    // Another provider's worker still settles its own rows: the reservation holds only Claude input.
    let codex = intake_route::route("codex", CH);
    assert_eq!(codex, IntakeRoute::Unselected);
    assert_eq!(intake_route::transient_placement("codex", CH, &codex), None);
    let held = intake_route::held_input_channels("codex").await.unwrap();
    assert!(!held.contains(&CH.to_string()));
    assert!(
        intake_route::held_input_channels("claude")
            .await
            .unwrap()
            .contains(&CH.to_string())
    );
    drop(hosts);
    assert_eq!(intake_route::route("claude", CH), IntakeRoute::Unselected);
}
