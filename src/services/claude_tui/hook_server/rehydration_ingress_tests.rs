#![cfg(unix)]

use super::*;
use crate::services::claude_tui::hook_server::observation_ingress::tests::*;
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context::*, binding_events::*};
use std::cell::RefCell;

struct View {
    tmux: String,
    channel: u64,
    home: PathBuf,
    // Other live panes; the pass's dead-orphan sweep would otherwise evict their mappings.
    peers: Vec<String>,
}
thread_local! { static VIEW: RefCell<Option<View>> = const { RefCell::new(None) }; }
/// Read by every thread when set, so a pass the relay runs on its blocking pool sees it too.
static SHARED_VIEW: std::sync::Mutex<Option<View>> = std::sync::Mutex::new(None);
/// Each thread that read `SHARED_VIEW`.
static SHARED_READERS: std::sync::Mutex<Vec<std::thread::ThreadId>> =
    std::sync::Mutex::new(Vec::new());

/// This thread's view, else the shared one.
fn view<T>(read: impl Fn(&View) -> T) -> Option<T> {
    if let Some(seen) = VIEW.with_borrow(|v| v.as_ref().map(&read)) {
        return Some(seen);
    }
    let shared = SHARED_VIEW.lock().unwrap_or_else(|e| e.into_inner());
    let seen = shared.as_ref().map(&read)?;
    let mut readers = SHARED_READERS.lock().unwrap_or_else(|e| e.into_inner());
    readers.push(std::thread::current().id());
    Some(seen)
}
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        VIEW.with_borrow_mut(|v| *v = None);
        dedupe::pane_registration::BEFORE_JUDGED.with_borrow_mut(|v| *v = None);
        dedupe::pane_registration::BLOCK_ALIAS.set(false);
        dedupe::pane_registration::BEFORE_COMPLETE.with_borrow_mut(|v| *v = None);
    }
}

pub(super) fn claude_session_names() -> Result<Vec<String>, String> {
    if let Some(names) = view(|v| std::iter::once(&v.tmux).chain(&v.peers).cloned().collect()) {
        return Ok(names);
    }
    crate::services::platform::tmux::list_session_names()
}
pub(super) fn claude_pane_live(tmux: &str) -> bool {
    if let Some(live) = view(|v| v.tmux == tmux || v.peers.iter().any(|p| p == tmux)) {
        return live;
    }
    crate::services::tmux_diagnostics::tmux_session_has_live_pane(tmux)
}
pub(super) fn claude_channel(tmux: &str) -> Option<u64> {
    if let Some(channel) = view(|v| (v.tmux == tmux).then_some(v.channel)) {
        return channel;
    }
    resolve_rehydrated_claude_tmux_channel_id(tmux)
}
pub(crate) fn claude_home() -> Option<PathBuf> {
    view(|v| v.home.clone())
}

/// The real single-pane pass under the owner test's known live pane and account home.
pub(in crate::services::discord) fn rehydrate_owner_pane_for_tests(
    shared: &Arc<SharedData>,
    tmux: &str,
    channel: u64,
    home: &Path,
) -> Option<tokio::task::JoinHandle<()>> {
    VIEW.with_borrow_mut(|v| {
        *v = Some(View {
            tmux: tmux.into(),
            channel,
            home: home.into(),
            peers: Vec::new(),
        })
    });
    let _reset = Reset;
    super::rehydrate_claude_tui_pane(shared, tmux)
}

struct RegistrationRace {
    tmux: String,
    channel: u64,
    h: String,
    a: String,
    b: String,
    context: BindingContext,
    payload: serde_json::Value,
}
impl RegistrationRace {
    fn new(root: &Path, channel: u64) -> Self {
        let (tmux, h, a, b) = (
            format!("registration-race-{}", uuid()),
            uuid(),
            uuid(),
            uuid(),
        );
        let home = root.join("claude-home");
        let cwd = root.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let a_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            &cwd,
            &a,
            Some(&home),
        )
        .unwrap();
        std::fs::create_dir_all(a_path.parent().unwrap()).unwrap();
        let b_path = a_path.parent().unwrap().join(format!("{b}.jsonl"));
        std::fs::write(&a_path, format!("{{\"sessionId\":\"{a}\"}}\n")).unwrap();
        std::fs::write(&b_path, format!("{{\"sessionId\":\"{b}\"}}\n")).unwrap();
        let context = BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: tmux.clone(),
            channel_id: Some(channel),
            owner_runtime_root: root.display().to_string(),
            host: None,
            expected_native_session_id: Some(h.clone()),
            launch_mode: "fresh".into(),
            provider_root: Some(home.clone()),
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        };
        let prepared = PreparedIncarnation::create(context.clone()).unwrap();
        use crate::services::tmux_common as tc;
        let script = tc::session_temp_path(&tmux, tc::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT);
        std::fs::create_dir_all(Path::new(&script).parent().unwrap()).unwrap();
        std::fs::write(
            &script,
            format!(
                "{}cd '{}'\nexec 'claude' '--session-id' '{}'\n",
                prepared.env_lines(),
                cwd.display(),
                a
            ),
        )
        .unwrap();
        std::fs::write(
            tc::session_temp_path(&tmux, "spawn_nonce"),
            &context.execution_nonce,
        )
        .unwrap();
        VIEW.with_borrow_mut(|v| {
            *v = Some(View {
                tmux: tmux.clone(),
                channel,
                home,
                peers: Vec::new(),
            })
        });
        Self {
            tmux,
            channel,
            h,
            a,
            b: b.clone(),
            context,
            payload: serde_json::json!({"session_id":b,"source":"clear","transcript_path":b_path}),
        }
    }
    fn envelope(&self) -> HookBindingEnvelope {
        HookBindingEnvelope {
            context: CapturedContext::Captured(self.context.clone().into()),
            observed: ObservedHookProcess::default(),
        }
    }
}

/// A hook adopts B while the pass holds an older snapshot of the pane; the pass must not put that
/// snapshot's source back, now or on the next pass. `launch` takes the launch-script refresh.
fn stale_snapshot_keeps_the_adoption(launch: bool) {
    use crate::services::claude_tui::hook_server::adoption_retry::{
        AdoptionHttp, DurableKind, adopt_from_hook,
    };
    let (root, _env) = crate::services::tui_prompt_dedupe::binding_context::tests::fixture();
    let _ingress = Ingress::new();
    let _reset = Reset;
    let race = RegistrationRace::new(root.path(), if launch { 7_497 } else { 7_498 });
    let (tmux, channel, b) = (race.tmux.clone(), race.channel, race.b.clone());
    let a_path = ingress_transcript_dir(&race).join(format!("{}.jsonl", race.a));
    let (stale, stale_path) = if launch {
        // A binding the launch script may replace: its transcript is gone, and with no channel
        // mapped yet only the launch gate judges it.
        let x = uuid();
        (x.clone(), a_path.with_file_name(format!("{x}.jsonl")))
    } else {
        use crate::services::tmux_common as tc;
        std::fs::remove_file(tc::session_temp_path(
            &tmux,
            tc::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT,
        ))
        .unwrap();
        (race.a.clone(), a_path)
    };
    // The source the pass would register: the launch script's A, or the snapshot's own binding.
    let candidate = if launch {
        race.a.clone()
    } else {
        stale.clone()
    };
    dedupe::register_provider_session("claude", &stale, &tmux);
    dedupe::register_tmux_runtime_binding(&tmux, claude(&stale_path, &stale));
    let names = |session: &str| {
        let names = |e: &BindingEvent| match &e.new {
            BindingTarget::Source(s) | BindingTarget::Resolved { source: s, .. } => {
                s.session_id == session
            }
            _ => false,
        };
        events(channel).iter().filter(|e| names(e)).count()
    };
    let (seam_stale, seam_b, payload) = (stale.clone(), b.clone(), race.payload.clone());
    dedupe::pane_registration::BEFORE_JUDGED.with_borrow_mut(|v| {
        *v = Some(Box::new(move || {
            let hook = HookSignal::from_payload_for_test("session_start", &payload);
            let adopted = adopt_from_hook(&seam_stale, &seam_b, &hook);
            assert_eq!(adopted, AdoptionHttp::Durable(DurableKind::Adopted));
        }))
    });
    let shared = crate::services::discord::make_shared_data_for_tests();
    rehydrate_existing_claude_tui_bindings(&shared);
    assert!(
        dedupe::pane_registration::BEFORE_JUDGED.with_borrow(Option::is_none),
        "the pass reached its registration"
    );
    let bound = || dedupe::runtime_binding_for_tmux_session(&tmux).and_then(|b| b.session_id);
    assert_eq!(bound(), Some(b.clone()), "the adoption stands");
    let logged = events(channel).len();
    assert_eq!(names(&b), 1, "B logged once");
    assert_eq!(names(&candidate), 0, "the stale source is not logged");
    let refused = dedupe::pane_registration::pane_registration_failed(&candidate, None);
    assert!(
        !refused,
        "the given-up registration leaves the pane's hooks admitted"
    );
    let _ = dedupe::clear_claude_session_rotation(&tmux);
    rehydrate_existing_claude_tui_bindings(&shared);
    assert_eq!(bound(), Some(b.clone()), "the next pass keeps B");
    assert_eq!(names(&candidate), 0);
    assert_eq!(
        events(channel).len(),
        logged,
        "the next pass logs nothing new"
    );
}

fn ingress_transcript_dir(race: &RegistrationRace) -> PathBuf {
    let path = race.payload["transcript_path"].as_str().unwrap();
    Path::new(path).parent().unwrap().to_path_buf()
}

#[test]
fn a_stale_snapshot_never_re_registers_over_a_hook_adoption() {
    stale_snapshot_keeps_the_adoption(false);
}

const NEIGHBOUR_CHILD: &str = "ADK_T3BB_NEIGHBOUR_CHILD";

/// Runs `name` alone in a child process with its own runtime root; true inside that child. A
/// child still running after a minute fails the test.
fn in_child(name: &str) -> bool {
    if std::env::var_os(NEIGHBOUR_CHILD).is_some() {
        return true;
    }
    let root = tempfile::tempdir().unwrap();
    let qualified = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &qualified, "--nocapture"])
        .env(NEIGHBOUR_CHILD, "1")
        .env("AGENTDESK_ROOT_DIR", root.path())
        .env("TMPDIR", root.path())
        .env_remove("DATABASE_URL")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            panic!("{name} did not finish: the neighbour's rehydration waited on the adoption");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
    false
}

/// Legacy has started; the stalled pin never reads anything else.
struct Started;

impl crate::services::tui_o::writer::adoption::LegacyView for Started {
    fn started(&self) -> bool {
        true
    }
    fn cursor(&self, _: &str) -> crate::services::tui_o::writer::adoption::LegacyCursor {
        crate::services::tui_o::writer::adoption::LegacyCursor::Unbound
    }
    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        None
    }
    fn tail_running(&self, _: &str) -> bool {
        false
    }
}

#[path = "../../discord/tui_prompt_relay/rehydration_pending_tests.rs"]
mod pending;

#[path = "../../discord/tui_prompt_relay/headless_tests.rs"]
mod headless;

#[test]
fn a_rehydrated_replacement_execution_uses_its_matching_launch_context_once() {
    use crate::services::tmux_common as tc;
    let (root, _env) = crate::services::tui_prompt_dedupe::binding_context::tests::fixture();
    let _ingress = Ingress::new();
    let _reset = Reset;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let mut peers = Vec::new();
    for (index, (mode, expected_cause)) in [
        ("fresh", BindingCause::Startup),
        ("resume", BindingCause::Resume),
    ]
    .into_iter()
    .enumerate()
    {
        let (tmux, channel, old, new) = (
            format!("replacement-launch-{}", uuid()),
            7_510 + index as u64,
            uuid(),
            uuid(),
        );
        let home = root.path().join("claude-home");
        let cwd = root.path().join(format!("project-{index}"));
        std::fs::create_dir_all(&cwd).unwrap();
        let path = |session: &str| {
            crate::services::claude_tui::transcript_tail::claude_transcript_path(
                &cwd,
                session,
                Some(&home),
            )
            .unwrap()
        };
        let (old_path, new_path) = (path(&old), path(&new));
        std::fs::create_dir_all(old_path.parent().unwrap()).unwrap();
        std::fs::write(&old_path, format!("{{\"sessionId\":\"{old}\"}}\n")).unwrap();
        std::fs::write(&new_path, format!("{{\"sessionId\":\"{new}\"}}\n")).unwrap();
        let prepare = |session: &str, mode: &str| {
            let prepared = PreparedIncarnation::create(BindingContext {
                schema: 1,
                provider: "claude".into(),
                created_at: chrono::Utc::now(),
                execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
                tmux_session: tmux.clone(),
                channel_id: Some(channel),
                owner_runtime_root: root.path().display().to_string(),
                host: None,
                expected_native_session_id: Some(session.into()),
                launch_mode: mode.into(),
                provider_root: Some(home.clone()),
                first_prompt_digest: None,
                source_policy: None,
                resume_start: None,
            })
            .unwrap();
            let marker = tc::session_temp_path(&tmux, "spawn_nonce");
            std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(marker, &prepared.context.execution_nonce).unwrap();
            prepared
        };
        let previous = prepare(&old, "fresh");
        assert!(dedupe::register_rehydrated_tmux_runtime_binding(
            "claude",
            &tmux,
            channel,
            claude(&old_path, &old),
        ));
        let launched = prepare(&new, mode);
        let selector = if mode == "resume" {
            "--resume"
        } else {
            "--session-id"
        };
        std::fs::write(
            tc::session_temp_path(&tmux, tc::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT),
            format!(
                "{}cd '{}'\nexec 'claude' '{selector}' '{new}'\n",
                launched.env_lines(),
                cwd.display(),
            ),
        )
        .unwrap();
        VIEW.with_borrow_mut(|v| {
            *v = Some(View {
                tmux: tmux.clone(),
                channel,
                home,
                peers: peers.clone(),
            })
        });
        rehydrate_existing_claude_tui_bindings(&shared);
        let logged = events(channel);
        assert_eq!(logged.len(), 2, "{mode}: one replacement was logged");
        assert_eq!(
            logged[0].execution_nonce.as_deref(),
            Some(previous.context.execution_nonce.as_str())
        );
        let replacement = &logged[1];
        assert_eq!(replacement.cause, expected_cause, "{mode}");
        assert_eq!(
            replacement.execution_nonce.as_deref(),
            Some(launched.context.execution_nonce.as_str())
        );
        assert_eq!(replacement.old.as_ref().unwrap().session_id, old);
        assert!(
            matches!(&replacement.new, BindingTarget::Source(source) if source.session_id == new)
        );
        assert!(replacement.evidence.hook_event.is_none());
        assert!(replacement.parent_hint.is_none());
        assert_eq!(
            dedupe::runtime_binding_for_tmux_session(&tmux)
                .unwrap()
                .session_id
                .as_deref(),
            Some(new.as_str())
        );
        rehydrate_existing_claude_tui_bindings(&shared);
        assert_eq!(
            events(channel),
            logged,
            "{mode}: the same execution is unchanged"
        );
        peers.push(tmux);
    }
}

#[path = "o_restart_preservation_tests.rs"]
mod o_restart;

#[test]
fn hook_refresh_same_uuid_stop_retries_until_the_writer_can_apply_it() {
    use crate::services::tui_o::{
        ownership::OwnershipGate,
        shadow::{ShadowProvider, binding_reader::source_id_for, capture::renumber},
        store::{InitSource, Initialized, OStore, StoreConfig},
        writer::{
            binding::BindingLog,
            deliver::ChannelWriter,
            host::test_io::{Alarms, AnyLease, Posts},
            pieces::UnitDeriver,
            rotation::Sources,
        },
    };
    use sha2::Digest;
    let (root, _env) = dedupe::binding_context::tests::fixture();
    let ingress = Ingress::new();
    let _reset = Reset;
    let race = RegistrationRace::new(root.path(), 7_557);
    let channel = race.channel;
    let path = PathBuf::from(race.payload["transcript_path"].as_str().unwrap())
        .with_file_name(format!("{}.jsonl", race.a));
    let restore = || {
        assert!(dedupe::register_rehydrated_tmux_runtime_binding(
            "claude",
            &race.tmux,
            channel,
            claude(&path, &race.a)
        ));
        dedupe::register_provider_session("claude", &race.a, &race.tmux);
    };
    restore();
    let payload = serde_json::json!({"session_id":race.a,"transcript_path":path});
    assert_eq!(
        ingress.claude_hook("SessionStart", &race.a, &payload, Some(&uuid())),
        202
    );
    let old = source_id_for(&race.a, &path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let prefix_hash = hex::encode(sha2::Sha256::digest(&bytes));
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
        .unwrap()
        .unwrap();
    let era = store
        .begin_fixture_era(&[channel], chrono::Utc::now(), |channel| {
            Ok(Initialized {
                channel,
                sources: vec![InitSource {
                    source_id: old.clone(),
                    delivery_start: bytes.len() as u64,
                    prefix_hash: prefix_hash.clone(),
                }],
                initial_anchor: 100,
                build_digest: "fixture".into(),
                at: chrono::Utc::now(),
                policy_parent: None,
            })
        })
        .unwrap();
    dedupe::reset_state_for_tests();
    backdate_fixture_pin(channel, &old);
    ingress.hold_discovery();
    let _shift = renumber::shift(&path, 1 << 40);
    let request = uuid();
    let header = race.envelope().encode().unwrap();
    let uri = format!("/hooks/claude/Stop?session_id={}", race.a);
    let send = || {
        ingress
            .send_envelope(&uri, &payload, Some(&request), Some(&header))
            .0
    };
    let seq = events(channel).len();
    assert_eq!(send(), 425);
    assert_eq!(events(channel).len(), seq);
    restore();
    assert_eq!(send(), 202);
    assert_eq!(send(), 202);
    let refreshed: Vec<_> = events(channel)
        .into_iter()
        .filter(|event| {
            event.cause == BindingCause::SameSessionVerified
                && event.evidence.hook_event.as_deref() == Some("stop")
        })
        .collect();
    assert_eq!(refreshed.len(), 1);
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let mut writer = ChannelWriter::new(
        store.open_channel(&era, channel).unwrap().unwrap(),
        gate,
        Arc::new(Posts::default()),
        AnyLease,
        Alarms::default(),
    );
    let mut sources = Sources::new(channel, ShadowProvider::Claude, Arc::new(BindingLog));
    sources
        .resume(
            &mut writer,
            &mut UnitDeriver::new(channel, ShadowProvider::Claude),
            &mut std::collections::VecDeque::new(),
        )
        .unwrap();
    sources.follow(&mut writer).unwrap();
    let current = source_id_for(&race.a, &path).unwrap();
    assert_eq!(
        writer.store().binding_checkpoint().unwrap(),
        Some(refreshed[0].seq)
    );
    assert_eq!(
        writer.store().cursor(&current).unwrap().prefix_hash,
        prefix_hash
    );
    assert!(writer.store().cursor(&old).is_none());
}
