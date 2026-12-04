//! A reserved store-less Claude channel through the real host: a transcript bound after the floor
//! commits before its first output; a moved source rebases on proof the old one was delivered.

use super::super::late_host::Legacy;
use super::*;
use crate::config::Config;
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

    fn root(&self) -> &Path {
        self.harness._runtime.path()
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

/// A reserved host over `before`, a log already written as the reservation reads it first.
async fn reserved(channel: u64, before: impl FnOnce(&Harness, &Binds) -> PathBuf) -> Reserved {
    reserved_for(channel, None, before).await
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
    let harness = fresh_on(channel);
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
    assert_eq!(reserved_adoption(channel), Adoption::Deferred);
    fixture
}

fn reserved_adoption(channel: u64) -> Adoption {
    test_override::with_channels(|boot| {
        boot.unwrap()
            .output_candidate_for_test(channel)
            .unwrap()
            .peek()
    })
}

async fn settle() {
    for _ in 0..4 {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        polls(3).await;
    }
}

/// The old transcript answered past Legacy's frontier, or delivered when `delivered` but with its
/// commit taken; Legacy then moves to a cleared transcript and delivers its whole turn.
async fn moved_on(channel: u64, delivered: bool) -> (Reserved, SourceId, u64) {
    let head = prompted();
    let old = [head.clone(), answer("msg_0", "old"), turn_end()].concat();
    let f = reserved(channel, |h, binds| {
        let path = h._runtime.path().join("old.jsonl");
        std::fs::write(&path, &old).unwrap();
        binds.source(h._runtime.path(), "n-old", &path);
        path
    })
    .await;
    let frontier = if delivered { old.len() } else { head.len() };
    f.legacy.frontier.store(frontier as u64, Ordering::SeqCst);
    // A new Discord turn takes the commit of the old transcript Legacy delivered and sampled.
    if delivered {
        let io = f.io.clone();
        test_hook::set(channel, Step::AfterFence, move || {
            io.busy.store(true, Ordering::SeqCst);
            Err("the new turn claimed the mailbox".into())
        });
    }
    settle().await;
    assert_eq!(adoption(channel), Adoption::Deferred);
    let new = [prompted(), answer("msg_1", "new"), turn_end()].concat();
    let path = f.file("new.jsonl", &new);
    let moved = Legacy {
        path: path.clone(),
        frontier: AtomicU64::new(new.len() as u64),
    };
    *f.io.legacy.lock().unwrap() = Some(Arc::new(moved));
    let source = f.binds.source(f.root(), "n-new", &path);
    f.io.busy.store(false, Ordering::SeqCst);
    settle().await;
    settle().await;
    (f, source, new.len() as u64)
}

/// With the old transcript's answer undelivered, the cleared one finishing its turn and Legacy
/// delivering it to EOF does not let O start the old one at EOF: the channel stays Legacy's.
#[tokio::test(start_paused = true)]
async fn late_claude_fallback_keeps_an_undelivered_old_transcript_owed_after_the_new_turn() {
    const CH: u64 = 63_761_906;
    let (f, _, _) = moved_on(CH, false).await;
    assert_eq!(
        adoption(CH),
        Adoption::Deferred,
        "{:?}",
        f.io.alarms.released()
    );
    assert!(!f.harness.store.has_channel_dir(CH));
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
        let marker = crate::services::tmux_common::session_temp_path(&tmux, "spawn_nonce");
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

#[cfg(unix)]
#[tokio::test]
async fn existing_tmux_thread_holds_buffered_body_until_previous_sources_are_proven_pg() {
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::cutover::{
        BodyClaim, BodySend, BodySite, IdentityError, claim_then_send_at,
    };
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
    use crate::services::turn_host::{self, TurnHost};

    const CH: u64 = 8_118_132;
    const PARENT: u64 = 8_118_133;
    const KEY: &str = "test-node:claude-takeover-fixture-8118132";
    const OLD: &str = "c1a0de00-0000-4000-8000-000000007619";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'disconnected', 'discord_channel', '0123456789abcdef', $2)")
        .bind(KEY)
        .bind(CH.to_string())
        .execute(&pool)
        .await.unwrap();
    let _hosts =
        crate::config::session_hosts::force_for_test(Some("test-node"), &[(PARENT, "test-node")]);
    let _policy = reserve_for(CH, Some(PARENT));
    assert!(matches!(
        turn_host::for_turn(Some(&pool), &ProviderKind::Claude, CH, Some(KEY)).await,
        TurnHost::Tmux
    ));
    tokio::time::pause();
    let mut f = reserved_for(CH, Some(PARENT), |h, binds| {
        let root = h._runtime.path();
        for (name, nonce) in [("old-source", "old"), ("middle-source", "middle")] {
            let path = root.join(name);
            std::fs::write(
                &path,
                record(serde_json::json!({"type": "mode", "sessionId": OLD})),
            )
            .unwrap();
            let source = source_id_for(OLD, &path).unwrap();
            binds.bind(root, nonce, p5::BindingTarget::Source(source));
        }
        root.join("middle-source")
    })
    .await;
    let missing = f.root().join("old-source");
    let aside = f.root().join("old-source-aside");
    std::fs::rename(&missing, &aside).unwrap();
    *f.io.custody.lock().unwrap() = Ok(Custody::Active);
    let policy = cutover::claude_thread::launch_policy(CH);
    assert!(policy.is_some());
    let launch = PreparedIncarnation::prepare_pinned(
        "claude",
        &f.binds.tmux,
        Some(CH),
        Some(SESSION),
        false,
        Some(f.root().to_owned()),
        (None, policy),
    )
    .unwrap();
    crate::services::tmux_common::host_marker::record_tmux_host_marker(&f.binds.tmux);
    let nonce = &launch.context.execution_nonce;
    std::fs::write(
        crate::services::tmux_common::session_temp_path(&f.binds.tmux, "spawn_nonce"),
        nonce,
    )
    .unwrap();
    let tmux = f.binds.tmux.clone();
    let claim = BodyClaim::tmux(CH, Some(&tmux));
    let legacy = std::cell::Cell::new(0);
    let send = || async { legacy.set(legacy.get() + 1) };
    assert_eq!(
        claim_then_send_at(BodySite::WatcherStreaming, Some(claim), send).await,
        Err(IdentityError::ChildDeliveryHeld)
    );
    {
        let _before_restore = test_override::force_channels(&[(PARENT, ClaudeTui)]);
        assert_eq!(claim.peek(), Err(IdentityError::ChildDeliveryHeld));
    }
    let path = f.file(
        "current.jsonl",
        &[
            prompted(),
            answer("msg_2", "buffered child answer"),
            turn_end(),
        ]
        .concat(),
    );
    let source = f.binds.source(f.root(), nonce, &path);
    f.binds.append(
        f.root(),
        nonce,
        Some(source.clone()),
        p5::BindingTarget::Source(source.clone()),
        p5::BindingCause::SameSessionVerified,
    );
    settle().await;
    assert_eq!(reserved_adoption(CH), Adoption::Deferred);
    assert!(f.harness.port.posts().is_empty());
    assert_eq!(
        claim_then_send_at(BodySite::WatcherStreaming, Some(claim), send).await,
        Err(IdentityError::ChildDeliveryHeld)
    );
    assert_eq!(legacy.get(), 0);
    f.stop_host().await;
    let boot = boot_for(PARENT);
    boot.reserve_boot_children(&[(CH, PARENT)]);
    let _restored = test_override::force_boot(boot);
    assert_eq!(claim.peek(), Err(IdentityError::ChildDeliveryHeld));
    cutover::claude_thread::record_restored(&thread_for(CH, PARENT), &f.binds.tmux);
    assert_eq!(reserved_adoption(CH), Adoption::Deferred);
    f.start_host();
    tokio::time::advance(std::time::Duration::from_secs(81 * 60)).await;
    settle().await;
    assert_eq!(claim.peek(), Err(IdentityError::ChildDeliveryHeld));
    assert_eq!(reserved_adoption(CH), Adoption::Deferred);
    assert!(f.harness.port.posts().is_empty());
    *f.io.custody.lock().unwrap() = Ok(Custody::Free);
    *f.io.intake_pool.lock().unwrap() = Some(pool.clone());
    tokio::time::resume();
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        while f.body_posts().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(reserved_adoption(CH), Adoption::Committed);
    assert_eq!(f.init(), [(source, 0)]);
    assert_eq!(f.body_posts(), ["buffered child answer"]);
    assert_eq!(
        claim_then_send_at(BodySite::WatcherStreaming, Some(claim), send).await,
        Ok(BodySend::OwnedByO)
    );
    assert_eq!(legacy.get(), 0);
    f.stop_host().await;
    pool.close().await;
    db.drop().await;
}
