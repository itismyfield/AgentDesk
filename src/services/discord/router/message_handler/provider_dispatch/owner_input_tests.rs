//! The owner branch from `provider_dispatch::execute`: a real pane under a traced tmux, the
//! owner's actor, and what reached the pane read from the renderer's own record.
use super::super::{StreamingTurn, execute};
use super::*;
use crate::services::claude_tui::busy_inject::{StashChannelGuard, Timing};
use crate::services::claude_tui::input::submission::tests::{events, renderer_with, view, wait};
use crate::services::discord::queue_io::input_owner::admission::{
    AdmissionTicket, TurnBind, admit, exact_turn,
};
use crate::services::discord::queue_io::input_owner::drive::{Drive, Front, Handoff, claim_turn};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::session_host;
use crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture;
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub(in super::super) const PROMPT: &str = "owner busy question";
pub(super) const AUTHOR: &str = "7";
pub(super) const NAME: &str = "tester";
pub(in super::super) const BUSY: &str = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n\
    {\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"working\"}]}}\n";
const IDLE: &str = "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n";
/// Short confirm windows; a lock retry list, without which the busy entry never takes the lock.
static OWNER_TIMING: Timing = Timing {
    lock_retries: &[Duration::ZERO, Duration::from_millis(20)],
    settle: Duration::from_millis(30),
    confirm_window: Duration::from_millis(500),
    confirm_poll: Duration::from_millis(10),
};

/// The handoffs a drive made, each waiting for this thread's answer.
pub(super) type Inbox = std::sync::mpsc::Receiver<(Front, Settled)>;

fn handoff_inbox() -> (Handoff, Inbox) {
    let (fronts, inbox) = std::sync::mpsc::channel();
    let fronts = std::sync::Mutex::new(fronts);
    let handoff: Handoff = Arc::new(move |front| {
        let (reply, answer) = tokio::sync::oneshot::channel();
        let sent = fronts.lock().unwrap().send((front, reply));
        Box::pin(async move {
            sent.map_err(|e| e.to_string())?;
            answer.await.map_err(|e| e.to_string())?
        })
    });
    (handoff, inbox)
}

pub(super) struct Rig {
    pub(super) f: Fixture,
    pub(super) name: String,
    pub(super) channel: u64,
    pub(super) nonce: String,
    pub(super) renderer: std::path::PathBuf,
    pub(super) program: std::path::PathBuf,
    pub(super) runtime: tokio::runtime::Runtime,
    _registry: ChannelMailboxRegistry,
    pub(super) mailbox: ChannelMailboxHandle,
    ticket: AdmissionTicket,
    pub(super) original: PendingQueueItem,
    /// The database an idle turn's execution capacity is leased in, when a test gives one.
    pub(super) pool: std::sync::OnceLock<sqlx::PgPool>,
}

/// A known pane over `transcript` and an owner with one admitted original.
fn rig(name: &str, channel: u64, mode: &str, before: String, transcript: &str) -> Rig {
    rig_with_id(
        name,
        channel,
        mode,
        before,
        transcript,
        synthetic_id(channel),
    )
}

fn synthetic_id(channel: u64) -> u64 {
    8_000_000_000_000_005_000 + channel % 1000
}

/// As `rig`, with the admitted original under message `id`.
fn rig_with_id(
    name: &str,
    channel: u64,
    mode: &str,
    before: String,
    transcript: &str,
    id: u64,
) -> Rig {
    let f = Fixture::after_shared_test_env_lock();
    let nonce = format!("{:032x}", channel);
    let shown =
        crate::services::claude_tui::busy_inject::frame("discord", AUTHOR, NAME, &nonce, PROMPT);
    let renderer = renderer_with(&f, name, mode, before, transcript, &shown);
    owned_with_id(f, name, channel, renderer, "claude", id)
}

/// An owner with one admitted original over the `provider` pane in session `name`. Its tmux fails
/// loads while `fail-load` stays (once if it has content), `fail-dead`'s pane read, respawns on
/// `swap-after`, runs `after-<step>`.
pub(super) fn owned(
    f: Fixture,
    name: &str,
    channel: u64,
    renderer: std::path::PathBuf,
    provider: &str,
) -> Rig {
    owned_with_id(f, name, channel, renderer, provider, synthetic_id(channel))
}

fn owned_with_id(
    f: Fixture,
    name: &str,
    channel: u64,
    renderer: std::path::PathBuf,
    provider: &str,
    id: u64,
) -> Rig {
    let nonce = format!("{:032x}", channel);
    let pane = f.tmux(&[
        "display-message",
        "-p",
        "-t",
        &format!("={name}:"),
        "#{pane_id}",
    ]);
    let program = f.root.path().join(format!("{name}-owner-tmux"));
    let dir = f.root.path().join(format!("{name}-owner"));
    fs::create_dir_all(&dir).unwrap();
    let script = format!(
        "#!/bin/sh\nd='{dir}'\nprintf '%s\\n' \"$*\" >> \"$d/trace\"\n\
         case \"$*\" in *load-buffer*) [ ! -f \"$d/fail-load\" ] || {{ [ ! -s \"$d/fail-load\" ] || rm \"$d/fail-load\"; exit 1; }} ;; esac\n\
         case \"$*\" in *pane_dead*) [ ! -f \"$d/before-read\" ] || {{ sh \"$d/before-read\"; rm \"$d/before-read\"; }} ;; esac\n\
         case \"$*\" in *pane_dead*) [ ! -f \"$d/fail-dead\" ] || {{ rm \"$d/fail-dead\"; exit 1; }} ;; esac\n\
         case \"$*\" in *paste-buffer*) [ ! -f \"$d/before-paste\" ] || {{ sh \"$d/before-paste\" || printf 'before-paste rc=%s\\n' \"$?\" >> \"$d/hook-timeout\"; rm \"$d/before-paste\"; }} ;; esac\n\
         case \"$*\" in *send-keys*Enter*) [ ! -f \"$d/before-Enter\" ] || {{ sh \"$d/before-Enter\" || printf 'before-Enter rc=%s\\n' \"$?\" >> \"$d/hook-timeout\"; rm \"$d/before-Enter\"; }} ;; esac\n\
         '{shim}' \"$@\"; rc=$?\ncase \"$*\" in *load-buffer*) step=load ;; *paste-buffer*) step=paste ;; *C-s*) step=C-s ;; *send-keys*Enter*) step=Enter ;; *) step= ;; esac\n\
         if [ -n \"$step\" ] && [ \"$(cat \"$d/swap-after\" 2>/dev/null)\" = \"$step\" ]; then\n\
           rm \"$d/swap-after\"; '{real}' -L '{socket}' -f /dev/null respawn-pane -k -t '{pane}'\nfi\n\
         if [ -n \"$step\" ] && [ -f \"$d/after-$step\" ]; then sh \"$d/after-$step\" || printf 'after-%s rc=%s\\n' \"$step\" \"$?\" >> \"$d/hook-timeout\"; rm \"$d/after-$step\"; fi\nexit $rc\n",
        dir = dir.display(),
        shim = f.root.path().join("tmux").display(),
        real = f.real.display(),
        socket = f.socket,
    );
    fs::write(&program, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let root = session_host::current_tmux_owner_marker();
    let context = json!({"schema":1,"provider":provider,"created_at":chrono::Utc::now(),
        "execution_nonce":&nonce,"tmux_session":name,"channel_id":channel,
        "owner_runtime_root":root,"host":"owner-dispatch-test",
        "expected_native_session_id":null,"launch_mode":"fresh","provider_root":null});
    crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation::create(
        serde_json::from_value(context).unwrap(),
    )
    .unwrap();
    let marker = session_host::session_temp_path(name, "spawn_nonce");
    fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
    fs::write(marker, &nonce).unwrap();
    if provider == "claude" {
        crate::services::claude_tui::readiness::test_support::pre_source(
            name,
            &renderer.join("transcript"),
        );
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let entered = runtime.enter();
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
        "message_id":id,"channel_id":channel,"source_message_ids":[id],
        "queued_generation":1,"text":PROMPT,"queue_notice_claimed":false}))
    .unwrap();
    let ticket = AdmissionTicket::new();
    runtime.block_on(async {
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join("claude/input-owner-dispatch");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{channel}.json"));
        mailbox.v2_adopt(path, "input-owner".into()).await.unwrap();
        let admitted = admit(&mailbox, &original, ticket.clone()).await;
        assert!(matches!(
            admitted,
            crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
        ));
    });
    drop(entered);
    Rig {
        f,
        name: name.into(),
        channel,
        nonce,
        renderer,
        program,
        runtime,
        _registry: registry,
        mailbox,
        ticket,
        original,
        pool: std::sync::OnceLock::new(),
    }
}

impl Rig {
    pub(super) fn mark(&self, file: &str, value: &str) {
        let dir = self.f.root.path().join(format!("{}-owner", self.name));
        fs::write(dir.join(file), value).unwrap();
    }

    /// Routes the driver's own tmux writes through this rig's trace and hooks.
    fn trace_driver(&self) -> crate::config::TestEnvVarGuard {
        let bin = self.f.root.path().join("owner-driver-bin");
        fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink(&self.program, bin.join("tmux")).unwrap();
        crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(&bin)
    }

    fn assert_hooks_completed(&self) {
        let marker = self
            .f
            .root
            .path()
            .join(format!("{}-owner/hook-timeout", self.name));
        assert!(
            !marker.exists(),
            "fixture hook-timeout: {}",
            fs::read_to_string(marker).unwrap_or_default()
        );
    }

    /// One turn through `execute` with this rig's owner registered for its channel.
    pub(super) fn dispatch(
        &self,
        provider: ProviderKind,
        phase: target::Phase,
        transcript: &Path,
    ) -> Result<(), String> {
        self.dispatch_as(
            provider,
            phase,
            transcript,
            Execution::LocalTui,
            Some(&self.name),
        )
    }

    /// As `dispatch`, on `execution` and with or without a pane name on the turn.
    fn dispatch_as(
        &self,
        provider: ProviderKind,
        phase: target::Phase,
        transcript: &Path,
        execution: Execution,
        pane: Option<&str>,
    ) -> Result<(), String> {
        register(
            self.channel,
            self.registration(&provider, phase, transcript, execution),
        );
        self.with_turn(&provider, pane, |turn, sender| {
            let start =
                crate::services::discord::router::intake_dispatch::replay_admission::dormant_start(
                    "test",
                )
                .unwrap();
            execute(turn, start, sender, None)
        })
    }

    /// The owner's turn claim on `front`, as the turn that starts it makes it.
    pub(super) fn claim(&self, front: &Front) -> Option<FrontClaim> {
        let claimed = claim_turn(&self.mailbox, front.1.message_id, front);
        self.runtime.block_on(claimed).unwrap()
    }

    /// The turn's claim on `front`, then the drive's handoff entry with the owner as its argument.
    pub(super) fn handoff(
        &self,
        front: Front,
        provider: ProviderKind,
        phase: target::Phase,
        transcript: &Path,
    ) -> Result<(), String> {
        self.handoff_typed(front, provider, phase, transcript)
            .map_err(Into::into)
    }

    pub(super) fn handoff_typed(
        &self,
        front: Front,
        provider: ProviderKind,
        phase: target::Phase,
        transcript: &Path,
    ) -> InputResult {
        let claim = self
            .claim(&front)
            .ok_or_else(InputRefusal::front_not_granted)?;
        let (settled, _) = tokio::sync::oneshot::channel();
        self.execute_until(claim, (provider, phase, transcript), settled, None)
    }

    pub(super) fn execute(
        &self,
        claim: FrontClaim,
        provider: ProviderKind,
        phase: target::Phase,
        transcript: &Path,
    ) -> Result<(), String> {
        let (settled, _) = tokio::sync::oneshot::channel();
        self.execute_until(claim, (provider, phase, transcript), settled, None)
            .map_err(Into::into)
    }

    /// As `execute`, answering the drive on `settled` and observing the AI turn with `until_done`.
    pub(super) fn execute_until(
        &self,
        claim: FrontClaim,
        (provider, phase, transcript): (ProviderKind, target::Phase, &Path),
        settled: Settled,
        until_done: Option<super::UntilDone>,
    ) -> InputResult {
        let mut owner = self.registration(&provider, phase, transcript, Execution::LocalTui);
        if until_done.is_some() {
            owner.until_done = until_done;
        }
        self.with_turn(&provider, Some(&self.name), |turn, sender| {
            execute_front(turn, sender, claim, owner, settled)
        })
    }

    /// The owner's unattempted front, granted in the actor turn that read it.
    pub(super) fn granted_front(&self) -> Front {
        let granted = self.mailbox.v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            owner.grant_front(&front)?;
            Ok(front)
        });
        self.runtime.block_on(granted).unwrap()
    }

    pub(super) fn registration(
        &self,
        provider: &ProviderKind,
        phase: target::Phase,
        transcript: &Path,
        execution: Execution,
    ) -> Registration {
        if *provider == ProviderKind::Claude && phase == target::Phase::Idle {
            let binding =
                crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&self.name);
            let path = binding
                .as_ref()
                .map_or(transcript, |binding| Path::new(binding.relay_output_path()));
            crate::services::claude_tui::readiness::test_support::pre_source(&self.name, path);
        }
        let root = session_host::current_tmux_owner_marker();
        // A live pane's attempt names the transcript it was observed on.
        let source = if phase == target::Phase::Busy {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::metadata(transcript).unwrap();
            json!({"kind":"existing","session_id":format!("sid-{}", self.channel),
                "transcript":transcript.display().to_string(),
                "file":[meta.dev(), meta.ino()],"offset":meta.len()})
        } else {
            json!({"kind":"pre_source","expected_session_id":null,
                "expected_transcript":null,"binding_watermark":null})
        };
        Registration {
            native: None,
            mailbox: self.mailbox.clone(),
            execution,
            origin: InputOrigin::Discord,
            phase,
            attempt: json!({"nonce":self.nonce,"provider":provider.as_str(),
                "target":{"host":"tmux","owner":self.name,"root":root,"execution_nonce":self.nonce},
                "source":source}),
            sources: vec![self.original.message_id.to_string()],
            transcript: transcript.to_path_buf(),
            program: self.program.clone(),
            herdr: None,
            author: AUTHOR.into(),
            name: NAME.into(),
            clock: Arc::new(|| 10_000),
            timing: &OWNER_TIMING,
            // The rig's AI turn ends as soon as it is read.
            until_done: Some(Box::new(|| Ok(()))),
            native_pin_submitted: None,
            observation: None,
            recovery: Default::default(),
        }
    }

    pub(super) fn with_turn<R>(
        &self,
        provider: &ProviderKind,
        pane: Option<&str>,
        run: impl FnOnce(
            StreamingTurn<'_>,
            std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
        ) -> R,
    ) -> R {
        let host = TurnHost::Tmux;
        let turn = tmux_test_turn(self.pool.get(), provider, &host, self.channel, pane, PROMPT);
        let (sender, _receiver) = std::sync::mpsc::channel();
        let _entered = self.runtime.enter();
        run(turn, sender)
    }

    pub(super) fn transcript(&self) -> std::path::PathBuf {
        self.renderer.join("transcript")
    }

    pub(super) fn snapshot(&self) -> Value {
        self.runtime
            .block_on(self.mailbox.v2_request(|s| s.as_ref().unwrap().json()))
            .unwrap()
    }

    pub(super) fn bind(&self) -> TurnBind {
        self.runtime
            .block_on(exact_turn(&self.mailbox, &self.ticket, &self.original))
            .unwrap()
    }

    /// The pane's record once the last key has had time to land.
    pub(super) fn events(&self) -> Vec<String> {
        std::thread::sleep(Duration::from_millis(300));
        events(&self.renderer)
    }

    pub(super) fn delivered(&self) {
        let snapshot = self.snapshot();
        assert!(snapshot["head_injection"].is_null(), "{snapshot}");
        assert_eq!(
            snapshot["retained_inputs"],
            json!([]),
            "nothing re-held: {snapshot}"
        );
        assert!(
            snapshot["items"].as_array().unwrap().is_empty(),
            "{snapshot}"
        );
        assert!(matches!(self.bind(), TurnBind::Settled(turn) if turn.attempt == self.nonce));
    }

    /// The owner's drive on this rig, whose every handoff this thread answers through `serve`.
    pub(super) fn drive(&self) -> (Arc<Drive>, Inbox) {
        let (handoff, inbox) = handoff_inbox();
        let drive = Drive {
            notice: None,
            mailbox: self.mailbox.clone(),
            channel: self.channel,
            handoff,
            settled: None,
        };
        (Arc::new(drive), inbox)
    }

    pub(super) fn wake(&self, drive: &Arc<Drive>) {
        let _entered = self.runtime.enter();
        crate::services::discord::queue_io::input_owner::drive::wake(drive.clone());
    }

    /// Runs the next handoff the drive makes within `secs` through this rig's turn; `None` when it
    /// made none.
    pub(super) fn serve(
        &self,
        inbox: &Inbox,
        (provider, phase): &(ProviderKind, target::Phase),
        secs: u64,
    ) -> Option<Result<(), String>> {
        let (front, reply) = inbox.recv_timeout(Duration::from_secs(secs)).ok()?;
        let result = self.handoff_typed(front, provider.clone(), *phase, &self.transcript());
        let _ = reply.send(result.clone());
        Some(result.map_err(Into::into))
    }

    /// Content may have gone: the head stays, Unknown, and nothing is queued or sent again.
    pub(super) fn uncertain(&self) {
        let snapshot = self.snapshot();
        assert_eq!(snapshot["head_injection"]["phase"], "unknown", "{snapshot}");
        assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    }
}

/// The drive's handoff runs the owner's front from its arguments alone, with nothing registered
/// for the channel: a front it was not granted reserves nothing, the granted one is delivered once.
#[test]
fn the_front_handoff_runs_from_its_arguments_and_never_an_ungranted_front() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = rig("of-front", 7_272_510, "normal", view("", false), BUSY);
    let front = rig.granted_front();
    assert_eq!(front.0.as_deref(), Some(rig.ticket.as_str()));
    let mut other = front.clone();
    other.0 = Some("another-ticket".into());
    let transcript = rig.transcript();
    let refused = rig.handoff(
        other,
        ProviderKind::Claude,
        target::Phase::Busy,
        &transcript,
    );
    assert_eq!(refused, Err("NotSent(\"front_not_granted\")".into()));
    assert!(rig.events().is_empty(), "{:?}", rig.events());
    assert!(rig.snapshot()["head_injection"].is_null());
    let registered = REGISTERED
        .lock()
        .unwrap()
        .iter()
        .any(|(id, _)| *id == rig.channel);
    assert!(!registered, "nothing travels through the static");
    let result = rig.handoff(
        front.clone(),
        ProviderKind::Claude,
        target::Phase::Busy,
        &transcript,
    );
    assert_eq!(result, Ok(()), "the refused front left the grant in place");
    let again = rig.handoff(
        front,
        ProviderKind::Claude,
        target::Phase::Busy,
        &transcript,
    );
    assert_eq!(again, Err("NotSent(\"front_not_granted\")".into()));
    assert_eq!(rig.events(), ["paste", "Enter"]);
    rig.delivered();
}

/// A modal on an idle pane holds the front and leaves the pane's read with the held watch: nothing
/// is handed on while it stays, its closing wakes the drive to deliver once, a later wake nothing.
#[test]
fn a_closing_modal_wakes_the_drive_to_deliver_its_held_front_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let modal = "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEnter to select · Esc to cancel\n";
    let rig = rig("oi-watch", 7_272_551, "normal", modal.into(), IDLE);
    let (drive, inbox) = rig.drive();
    rig.wake(&drive);
    let idle = (ProviderKind::Claude, target::Phase::Idle);
    let held = rig.serve(&inbox, &idle, 10);
    assert_eq!(held, Some(Err("NotSent(\"Modal\")".into())));
    assert_eq!(
        rig.serve(&inbox, &idle, 5),
        None,
        "an open modal hands nothing on"
    );
    let pane = format!("={}:", rig.name);
    rig.f.tmux(&["send-keys", "-t", &pane, "C-u"]);
    wait("modal-closed", || rig.events() == ["clear"]);
    rig.f.tmux(&["clear-history", "-t", &pane]);
    assert_eq!(rig.serve(&inbox, &idle, 15), Some(Ok(())));
    assert_eq!(rig.events(), ["clear", "paste", "Enter"]);
    rig.delivered();
    rig.wake(&drive);
    assert_eq!(
        rig.serve(&inbox, &idle, 3),
        None,
        "a later wake hands on nothing"
    );
}

/// A busy pane's buffer that fails to load once is a cause the watch reads: its first look after the
/// hold wakes the drive, which pastes and enters once.
#[test]
fn a_busy_buffer_that_fails_to_load_once_is_pasted_once_without_another_wake() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = rig("ob-load-once", 7_272_598, "normal", view("", false), BUSY);
    rig.mark("fail-load", "once");
    let (drive, inbox) = rig.drive();
    rig.wake(&drive);
    let busy = (ProviderKind::Claude, target::Phase::Busy);
    let held = rig.serve(&inbox, &busy, 10);
    assert_eq!(held, Some(Err("NotSent(\"LoadFailed\")".into())));
    assert_eq!(rig.serve(&inbox, &busy, 15), Some(Ok(())));
    let events = rig.events();
    let count = |key: &str| events.iter().filter(|e| *e == key).count();
    assert_eq!((count("paste"), count("Enter")), (1, 1), "{events:?}");
    rig.delivered();
}

/// A busy pane over a person's draft whose original's readiness due passed before C-s gets no key,
/// C-s included: the leaf's own proof refuses the input for good.
#[test]
fn a_due_passed_before_c_s_parks_nothing_and_refuses_the_busy_input() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _listed = StashChannelGuard::new(7_272_512);
    let rig = rig("due-cs", 7_272_512, "normal", view("js", false), BUSY);
    // The rig's owner clock reads 10 000: a hold started at 0 is due exactly then.
    let held = rig.mailbox.v2_request(|slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let front = owner.front().ok_or("no front")?;
        owner.hold_readiness(&front, "test", 0).map(drop)
    });
    rig.runtime.block_on(held).unwrap();
    let result = rig.dispatch(ProviderKind::Claude, target::Phase::Busy, &rig.transcript());
    assert!(result.is_err(), "{result:?}");
    assert!(rig.events().is_empty(), "no key: {:?}", rig.events());
    let snapshot = rig.snapshot();
    assert_eq!(
        snapshot["refused_inputs"].as_array().map(Vec::len),
        Some(1),
        "{snapshot}"
    );
    assert!(snapshot["head_injection"].is_null(), "{snapshot}");
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
}

/// The prepared attempt as dispatch holds it before any launch: its target names no execution
/// the launch will create.
fn prepared_before_launch(rig: &Rig) -> Registration {
    Registration {
        native: None,
        mailbox: rig.mailbox.clone(),
        execution: Execution::LocalTui,
        origin: InputOrigin::Discord,
        phase: target::Phase::Absent,
        attempt: json!({"nonce":rig.nonce,"provider":"claude",
            "target":{"host":"tmux","owner":rig.name,"root":"/prepared/root",
                "execution_nonce":"0".repeat(32)},
            "source":{"kind":"pre_source","expected_session_id":null,
                "expected_transcript":null,"binding_watermark":null}}),
        sources: vec![rig.original.message_id.to_string()],
        transcript: rig.transcript(),
        program: rig.program.clone(),
        herdr: None,
        author: AUTHOR.into(),
        name: NAME.into(),
        clock: Arc::new(|| 10_000),
        timing: &OWNER_TIMING,
        until_done: None,
        native_pin_submitted: None,
        observation: None,
        recovery: Default::default(),
    }
}

pub(super) fn legacy_launch(hook: cold_retry::CreateInput) -> scope::LaunchHook {
    Box::new(move |lineage, target, source, writer, submit| {
        hook(lineage, target, source, writer, submit).map_err(String::from)
    })
}

/// The created pane's first prompt through the owner's launch hook: the driver's submit on the
/// target read from the created pane.
fn created_first_prompt(rig: &Rig) -> Result<(), String> {
    let hook = created(
        prepared_before_launch(rig),
        PROMPT.into(),
        (scope::Lineage::Created, None),
        (None, reply_once(None)),
    );
    let _entered = rig.runtime.enter();
    submit_on_created_pane(legacy_launch(hook), &rig.name, &rig.transcript())
}

fn submit_on_created_pane(hook: scope::LaunchHook, name: &str, path: &Path) -> Result<(), String> {
    let target = scope::created_tmux_target("claude", name)?;
    let source = json!({"kind":"pre_source","expected_session_id":null,
        "expected_transcript":null,"binding_watermark":null});
    let (transcript, name) = (path.display().to_string(), name.to_owned());
    let submit: scope::CreatedSubmit = Box::new(move |frame| {
        crate::services::claude::first_input::submit_created(&transcript, 0, &name, &frame)
            .map(drop)
    });
    hook(scope::Lineage::Created, target, source, None, submit)
}

/// The tmux identity condition rejects a replacement between ready and the startup Enter.
#[test]
fn startup_enter_never_reaches_a_replaced_pane() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dialog = "Resume from summary\n❯ 1. Resume from summary\n  2. Resume full session\n\
        Enter to confirm · Esc to cancel\n";
    let rig = rig("oc-dialog-swap", 7_272_519, "normal", dialog.into(), IDLE);
    let _driver = rig.trace_driver();
    fs::write(rig.renderer.join("body"), "").unwrap();
    let replacement = "startup-replacement";
    let command = rig.f.receiver(replacement);
    fs::write(
        rig.f.root.path().join(replacement).join("screen"),
        view("", false),
    )
    .unwrap();
    let ready = rig.f.root.path().join(replacement).join("ready");
    let pane = rig.f.tmux(&[
        "display-message",
        "-p",
        "-t",
        &format!("={}:0", rig.name),
        "#{pane_id}",
    ]);
    let script = format!(
        "'{}' -L '{}' -f /dev/null respawn-pane -k -t '{}' \"{}\"\n\
        tries=0; while [ ! -f '{}' ]; do tries=$((tries+1)); [ \"$tries\" -lt 200 ] || exit 1; sleep 0.01; done\n",
        rig.f.real.display(),
        rig.f.socket,
        pane,
        command,
        ready.display()
    );
    rig.mark("before-Enter", &script);
    let result = created_first_prompt(&rig);
    assert!(result.is_err(), "{result:?}");
    rig.assert_hooks_completed();
    assert!(
        ready.exists(),
        "the replacement was running at the send boundary"
    );
    assert!(
        rig.events().is_empty(),
        "the original pane received no startup key"
    );
    rig.f.assert_enter(replacement, 0);
}

impl Rig {
    /// A fresh launch of this rig's pane whose first prompt the dispatch owner takes; `writer`
    /// replaces the physical writer the launch handed over.
    fn fresh_owned(&self, owner: &Path, writer: Option<&str>) -> Result<(), String> {
        let hook = legacy_launch(created(
            prepared_before_launch(self),
            PROMPT.into(),
            (scope::Lineage::Created, None),
            (None, reply_once(None)),
        ));
        let writer = writer.map(str::to_owned);
        let _hook = scope::install_launch(match writer {
            Some(writer) => Box::new(move |lineage, target, source, _, submit| {
                hook(lineage, target, source, Some(writer), submit)
            }),
            None => hook,
        });
        let _entered = self.runtime.enter();
        crate::services::claude::fresh_hold_for_tests(&self.transcript(), &self.name, owner, PROMPT)
    }

    /// The created session and its owner marker outlive an owner's settlement.
    fn kept(&self, owner: &Path) {
        self.f
            .tmux(&["has-session", "-t", &format!("={}", self.name)]);
        assert!(owner.exists(), "the owner marker stays");
    }
}

/// A created first prompt that fails after its first key stays Unknown and is never sent again;
/// the created session and its marker stay with the owner.
#[test]
fn owned_failure_after_a_key_keeps_the_created_session() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dialog = "Resume from summary\n❯ 1. Resume from summary\n  2. Resume full session\n\
        Enter to confirm · Esc to cancel\n";
    let rig = rig("oc-keyed", 7_272_518, "startup", dialog.into(), IDLE);
    let _driver = rig.trace_driver();
    let owner = rig.f.root.path().join("oc-keyed-marker");
    fs::write(&owner, "owner").unwrap();
    let result = start_failure::run_keyed_load_refusal(&rig, &owner);
    assert!(result.is_err(), "{result:?}");
    assert_eq!(rig.events(), ["Enter"]);
    rig.uncertain();
    assert!(matches!(rig.bind(), TurnBind::Armed(_)));
    rig.kept(&owner);
}

/// A Discord mock, a prior process's posted custody notice `posted` for the rig's original, and
/// the custody watch over it, on the rig's mailbox.
struct CustodyWatch {
    posts: crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock::DiscordMockState,
    server: tokio::task::AbortHandle,
    _shared: Arc<crate::services::discord::SharedData>,
}

impl CustodyWatch {
    fn start(rig: &Rig, posted: u64) -> Self {
        use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
        use crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_file_path;

        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().mailboxes = rig._registry.clone();
        let posts = discord_mock::DiscordMockState::new();
        posts.allow_channel(rig.channel);
        let server = rig.runtime.block_on(async {
            let (rest, gateway, server) = discord_mock::start(posts.clone()).await;
            let ctx = discord_mock::serenity_context(rest, gateway).await;
            assert!(shared.http.cached_serenity_ctx.set(ctx).is_ok());
            server.abort_handle()
        });
        let channel = poise::serenity_prelude::ChannelId::new(rig.channel);
        let input = rig.original.message_id;
        let notices = pending_queue_file_path(&ProviderKind::Claude, &shared.token_hash, channel)
            .unwrap()
            .with_extension("custody-notices");
        fs::create_dir_all(&notices).unwrap();
        posts.seed_message(posted, "custody notice from prior process");
        fs::write(
            notices.join(format!("{input}.json")),
            json!({"first_held_ms":0,"delivery":{"Posted":posted}}).to_string(),
        )
        .unwrap();
        let http = shared.serenity_http_or_token_fallback().unwrap();
        {
            let _entered = rig.runtime.enter();
            crate::services::discord::router::intake_dispatch::watch_notice_sources(
                (&shared, &http),
                &ProviderKind::Claude,
                channel,
                poise::serenity_prelude::MessageId::new(input),
                [],
            );
        }
        Self {
            posts,
            server,
            _shared: shared,
        }
    }

    /// The notice is still up after the watch has rechecked twice.
    fn assert_kept(&self, posted: u64, why: &str) {
        std::thread::sleep(Duration::from_secs(5));
        assert!(!self.posts.deleted().contains(&posted), "{why}");
    }

    fn assert_deleted(&self, rig: &Rig, posted: u64, what: &str) {
        rig.runtime
            .block_on(crate::test_support::wait::poll_within(
                async || {
                    self.posts
                        .deleted()
                        .contains(&posted)
                        .then_some(())
                        .ok_or_else(|| "custody notice still visible".to_string())
                },
                Duration::from_secs(8),
                what,
            ))
            .unwrap();
    }
}

impl Drop for CustodyWatch {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// An unconfirmed input the owner moved from its queue into retention keeps its custody notice;
/// only the owner's delivered settle lets the watch delete it.
#[test]
fn retained_unconfirmed_input_keeps_its_custody_notice_until_settled() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dialog = "Resume from summary\n❯ 1. Resume from summary\n  2. Resume full session\n\
        Enter to confirm · Esc to cancel\n";
    let rig = rig_with_id(
        "rc-keyed",
        7_272_597,
        "startup",
        dialog.into(),
        IDLE,
        1_500_000_000_000_000_597,
    );
    let _driver = rig.trace_driver();
    let owner = rig.f.root.path().join("rc-keyed-marker");
    fs::write(&owner, "owner").unwrap();
    assert!(start_failure::run_keyed_load_refusal(&rig, &owner).is_err());
    rig.uncertain();
    let due = rig.snapshot()["head_injection"]["confirmation_deadline_ms"]
        .as_u64()
        .unwrap_or(0);
    let retained = rig
        .runtime
        .block_on(rig.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            owner.tick(due)?;
            owner.json()
        }))
        .unwrap();
    assert_eq!(retained["items"], json!([]), "{retained}");
    let entry = &retained["retained_inputs"][0];
    assert_eq!(entry["notice"]["enqueued"], false, "{retained}");
    let key = json!({"identity": entry["input"]["identity"], "attempt": entry["input"]["attempt"]});

    let watch = CustodyWatch::start(&rig, 301);
    watch.assert_kept(301, "a retained, unsettled input keeps its custody notice");
    rig.runtime
        .block_on(rig.mailbox.v2_request(move |slot| {
            let key = serde_json::from_value(key).map_err(|e| e.to_string())?;
            slot.as_mut().ok_or("no owner")?.settle(&key, true, due + 1)
        }))
        .unwrap();
    watch.assert_deleted(&rig, 301, "the delivered settle clears the custody notice");
}

/// A proven-unsent input kept for a retry keeps its custody notice; once `/cancel-queued` clears
/// it, nothing will deliver it and the watch deletes the notice.
#[test]
fn cancelled_known_not_sent_input_clears_its_custody_notice() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = rig_with_id(
        "rc-cancel",
        7_272_598,
        "normal",
        view("", false),
        IDLE,
        1_500_000_000_000_000_598,
    );
    let retained = rig
        .runtime
        .block_on(rig.mailbox.v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            owner.grant_front(&front)?;
            owner
                .claim_turn(front.1.message_id, &front)
                .ok_or("no claim")?;
            let kind =
                serde_json::from_value(json!("endpoint_not_local")).map_err(|e| e.to_string())?;
            let number = owner.claim_number();
            let members = std::slice::from_ref(&front.1);
            owner.start_failed(&front, number, members, None, kind, "typed refusal")?;
            owner.json()
        }))
        .unwrap();
    assert_eq!(
        retained["retained_inputs"][0]["disposition"], "known_not_sent",
        "{retained}"
    );

    let watch = CustodyWatch::start(&rig, 302);
    watch.assert_kept(
        302,
        "a retained retry-required input keeps its custody notice",
    );
    // The transition `/cancel-queued` without an ID commits.
    let cleared = rig
        .runtime
        .block_on(rig.mailbox.v2_request(|slot| {
            slot.as_mut().ok_or("no owner")?.clear_waiting()?;
            slot.as_ref().ok_or("no owner")?.json()
        }))
        .unwrap();
    assert_eq!(
        cleared["retained_inputs"][0]["notice"]["kind"], "cleared",
        "{cleared}"
    );
    watch.assert_deleted(&rig, 302, "a cancelled input leaves no custody notice");
}

/// The turn's inflight row as the running turn records it: its pane and live transcript.
fn running_row(rig: &Rig, pane: &str) {
    let transcript = rig.transcript().display().to_string();
    let row = crate::services::discord::inflight::InflightTurnState::new(
        ProviderKind::Claude,
        rig.channel,
        None,
        7,
        1,
        2,
        "go".into(),
        Some(format!("sid-{}", rig.channel)),
        Some(pane.into()),
        Some(transcript),
        None,
        0,
    );
    crate::services::discord::inflight::save_inflight_state(&row).unwrap();
}

/// One author's consecutive input at the front goes into a busy turn as one prompt in order and one
/// attempt; input that never merges, or arrives after the claim, waits for the next.
#[test]
fn consecutive_input_goes_into_a_busy_turn_as_one_prompt() {
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    use crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_file_path;
    use crate::test_support::wait::poll_within;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = &rig("hb-unit", 7_272_596, "normal", view("", false), BUSY);
    running_row(rig, &rig.name);
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().mailboxes = rig._registry.clone();
    let posts = discord_mock::DiscordMockState::new();
    posts.allow_channel(rig.channel);
    let server = rig.runtime.block_on(async {
        let (rest, gateway, server) = discord_mock::start(posts.clone()).await;
        let ctx = discord_mock::serenity_context(rest, gateway).await;
        assert!(shared.http.cached_serenity_ctx.set(ctx).is_ok());
        server.abort_handle()
    });
    let hand = |front: Front| {
        let owner = (rig.mailbox.clone(), None);
        let handed = hand_busy(
            owner,
            ProviderKind::Claude,
            (rig.channel, front),
            Some(shared.clone()),
        );
        rig.runtime.block_on(handed)
    };
    assert_eq!(hand(rig.granted_front()), Ok(()));
    let queue = |offset: u64, text: &str, merge: bool| {
        let mut item = rig.original.clone();
        item.message_id = 1_500_000_000_000_000_000 + offset;
        item.source_message_ids = vec![item.message_id];
        (item.text, item.merge_consecutive) = (text.into(), merge);
        let ticket = AdmissionTicket::new();
        let admitted = rig
            .runtime
            .block_on(admit(&rig.mailbox, &item, ticket.clone()));
        assert!(matches!(
            admitted,
            crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
        ));
        move || {
            rig.runtime
                .block_on(exact_turn(&rig.mailbox, &ticket, &item))
                .unwrap()
        }
    };
    let (a, b) = (queue(1, "UNIT-A", true), queue(2, "UNIT-B", true));
    let _never_merges = queue(3, "UNIT-C", false);
    let channel = poise::serenity_prelude::ChannelId::new(rig.channel);
    let notices = pending_queue_file_path(&ProviderKind::Claude, &shared.token_hash, channel)
        .unwrap()
        .with_extension("custody-notices");
    fs::create_dir_all(&notices).unwrap();
    for (offset, posted) in [(1, 201), (2, 202)] {
        let input = 1_500_000_000_000_000_000_u64 + offset;
        posts.seed_message(posted, "custody notice from prior process");
        fs::write(
            notices.join(format!("{input}.json")),
            json!({"first_held_ms":0,"delivery":{"Posted":posted}}).to_string(),
        )
        .unwrap();
    }
    assert_eq!(hand(rig.granted_front()), Ok(()));
    let pasted = fs::read_to_string(rig.renderer.join("body")).unwrap();
    let at = |part: &str| (pasted.matches(part).count(), pasted.find(part));
    assert!(
        matches!((at("UNIT-A"), at("UNIT-B")), ((1, Some(x)), (1, Some(y))) if x < y),
        "{pasted}"
    );
    assert!(!pasted.contains("UNIT-C"), "{pasted}");
    assert!(matches!(a(), TurnBind::Settled(_)), "{:?}", a());
    assert_eq!(a(), b(), "one attempt settles both");
    rig.runtime
        .block_on(poll_within(
            async || {
                let deleted = posts.deleted();
                (deleted.contains(&201) && deleted.contains(&202))
                    .then_some(())
                    .ok_or_else(|| format!("prior custody notices still visible: {deleted:?}"))
            },
            Duration::from_secs(6),
            "busy handoff clears the head and merged follower notices",
        ))
        .unwrap();
    server.abort();
    assert_eq!(
        hand(rig.granted_front()),
        Ok(()),
        "the unmerged input goes next"
    );
    let f = queue(4, "UNIT-F", true);
    let claim = rig.claim(&rig.granted_front()).unwrap();
    let g = queue(5, "UNIT-G", true);
    let transcript = rig.transcript();
    let busy = target::Phase::Busy;
    assert_eq!(
        rig.execute(claim, ProviderKind::Claude, busy, &transcript),
        Ok(())
    );
    assert!(matches!(f(), TurnBind::Settled(_)), "{:?}", f());
    assert_eq!(
        g(),
        TurnBind::NotArmed,
        "input after the claim waits for the next unit"
    );
    assert_eq!(rig.snapshot()["items"].as_array().unwrap().len(), 1);
}

#[path = "owner_input_idle_tests.rs"]
pub(super) mod idle;

#[path = "owner_input_rollback_tests.rs"]
pub(in super::super) mod rollback;

#[path = "owner_start_failure_tests.rs"]
mod start_failure;

#[path = "owner_input_settled_front_tests.rs"]
mod settled_front;

type BusySubmissionObservation = (Result<(), String>, bool, Vec<bool>, Vec<String>);

/// Runs the actual pump/leaf/settlement and records the write flag at answer-observer entry.
fn actual_busy_submission_guard(
    name: &str,
    channel: u64,
    fail_pattern: Option<&str>,
) -> BusySubmissionObservation {
    use std::sync::atomic::{AtomicBool, Ordering};
    let rig = rig(name, channel, "normal", view("", false), BUSY);
    if let Some(pattern) = fail_pattern {
        let tail = format!(
            "'{}' \"$@\"; rc=$?",
            rig.f.root.path().join("tmux").display()
        );
        let script = fs::read_to_string(&rig.program).unwrap();
        assert_eq!(script.matches(&tail).count(), 1);
        let refused = format!("case \"$*\" in *{pattern}*) exit 1 ;; esac\n{tail}");
        fs::write(&rig.program, script.replacen(&tail, &refused, 1)).unwrap();
    }
    let submitted = Arc::new(AtomicBool::new(false));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let (flag, reads) = (submitted.clone(), observed.clone());
    let transcript = rig.transcript();
    let mut owner = rig.registration(
        &ProviderKind::Claude,
        target::Phase::Busy,
        &transcript,
        Execution::LocalTui,
    );
    owner.native_pin_submitted = Some(submitted.clone());
    owner.until_done = Some(Box::new(move || {
        reads.lock().unwrap().push(flag.load(Ordering::Acquire));
        Ok(())
    }));
    let claim = rig.claim(&rig.granted_front()).unwrap();
    let (settled, answer) = tokio::sync::oneshot::channel();
    let result = rig.with_turn(&ProviderKind::Claude, Some(&rig.name), |turn, sender| {
        execute_front(turn, sender, claim, owner, settled)
    });
    assert_eq!(
        rig.runtime.block_on(answer).unwrap(),
        result,
        "the actual drive hears its local write settlement"
    );
    if result.is_ok() {
        rig.delivered();
    } else {
        rig.uncertain();
    }
    let reads = observed.lock().unwrap().clone();
    (
        result.map_err(Into::into),
        submitted.load(Ordering::Acquire),
        reads,
        rig.events(),
    )
}

#[test]
fn busy_native_pin_submitted_write_arms_before_its_answer_observer() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (result, armed, observed, events) =
        actual_busy_submission_guard("pin-submitted", 7_807_703, None);
    assert_eq!(result, Ok(()));
    assert!(armed);
    assert_eq!(
        observed,
        [true],
        "the same actual path arms only its successful local settlement"
    );
    assert_eq!(events, ["paste", "Enter"]);
}

mod early_hourglass {
    use super::*;
    use crate::config::TestRuntimeRootGuard;
    use crate::services::cluster::intake_turn::{IntakeRequest, TurnKind};
    use crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests;
    use crate::services::discord::queue_io::input_owner::ingress::{self, BEFORE_RESUME, Intake};
    use crate::services::discord::runtime_store::allocate_and_publish_process_generation_for_tests;
    use crate::services::discord::turn_view_reconciler::{
        TurnViewTarget, note_intake_turn_started_current,
    };
    use crate::services::discord::{
        SharedData, make_shared_data_for_tests, queue_dispatch, queue_io,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::{ChannelId, Http, MessageId, UserId};
    use std::{cell::RefCell, sync::atomic::Ordering};
    use tokio::sync::oneshot;

    const FIRST: u64 = 100_000_000_839_801;
    const SECOND: u64 = 100_000_000_839_802;

    async fn ready(channel: ChannelId) -> Arc<SharedData> {
        ready_with(make_shared_data_for_tests(), channel).await
    }

    async fn ready_with(shared: Arc<SharedData>, channel: ChannelId) -> Arc<SharedData> {
        shared.restart.reconcile_done.store(true, Ordering::Release);
        let persistence = queue_dispatch::persistence_context(&shared, &shared.provider, channel);
        shared
            .mailbox(channel)
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        shared
    }

    struct Wake(ChannelId, Option<Arc<dyn Fn() + Send + Sync>>);

    impl Wake {
        fn install(channel: ChannelId, wake: impl Fn() + Send + Sync + 'static) -> Self {
            Self(
                channel,
                set_owner_wake_for_tests(channel, Some(Arc::new(wake))),
            )
        }
    }

    impl Drop for Wake {
        fn drop(&mut self) {
            set_owner_wake_for_tests(self.0, self.1.take());
        }
    }

    fn request(channel: ChannelId, id: u64) -> IntakeRequest {
        IntakeRequest {
            intake_outbox_id: None,
            channel_id: channel,
            user_msg_id: MessageId::new(id),
            source_message_ids: vec![],
            busy_followup_retry_user_msg_id: MessageId::new(id),
            request_owner: UserId::new(7),
            request_owner_name: "author".into(),
            user_text: format!("question {id}"),
            reply_to_user_message: false,
            defer_watcher_resume: false,
            wait_for_completion: false,
            merge_consecutive: false,
            reply_context: None,
            has_reply_boundary: false,
            dm_hint: None,
            turn_kind: TurnKind::Foreground,
            preserve_on_cancel: true,
        }
    }

    async fn accept(shared: &Arc<SharedData>, channel: ChannelId, id: u64) -> Option<Intake> {
        let request = request(channel, id);
        ingress::intake(
            shared,
            &shared.provider,
            &request,
            Vec::new(),
            ingress::IntakeSource::Live,
            false,
        )
        .await
    }

    fn reactions(shared: &SharedData, channel: ChannelId, id: u64) -> Vec<(char, bool)> {
        let target = TurnViewTarget::intake_user_message(channel, MessageId::new(id));
        shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target == target)
            .map(|op| (op.emoji, op.add))
            .collect()
    }

    #[tokio::test]
    async fn early_hourglass_only_idle_head_has_reaction_at_wake() {
        let _root = TestRuntimeRootGuard::new();
        let _generation = allocate_and_publish_process_generation_for_tests(true);
        await_within(
            async {
                let channel = ChannelId::new(839_801);
                let shared = ready(channel).await;
                let (seen, kept) = (Arc::new(Mutex::new(Vec::new())), shared.clone());
                let _wake = Wake::install(channel, {
                    let seen = seen.clone();
                    move || seen.lock().unwrap().push(reactions(&kept, channel, FIRST))
                });
                let (entered, reached) = oneshot::channel();
                let (release, resume) = oneshot::channel();
                let follower =
                    tokio::spawn(BEFORE_RESUME.scope(RefCell::new(Some((entered, resume))), {
                        let shared = shared.clone();
                        async move { accept(&shared, channel, SECOND).await }
                    }));
                reached.await.unwrap();
                assert_eq!(
                    accept(&shared, channel, FIRST).await,
                    Some(Intake::Accepted)
                );
                release.send(()).unwrap();
                assert_eq!(follower.await.unwrap(), Some(Intake::Accepted));
                assert_eq!(
                    *seen.lock().unwrap(),
                    [vec![('⏳', true)], vec![('⏳', true)]]
                );
                assert!(reactions(&shared, channel, SECOND).is_empty());
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test]
    async fn early_hourglass_handoff_reuses_start_or_restores_mailbox() {
        let _root = TestRuntimeRootGuard::new();
        let _generation = allocate_and_publish_process_generation_for_tests(true);
        await_within(
            async {
                let shared = make_shared_data_for_tests();
                shared.restart.reconcile_done.store(true, Ordering::Release);
                for (channel, starts) in [(839_811, true), (839_812, false)] {
                    let channel = ChannelId::new(channel);
                    let persistence =
                        queue_dispatch::persistence_context(&shared, &shared.provider, channel);
                    let mailbox = shared.mailbox(channel);
                    mailbox
                        .v2_ensure_channel(&persistence, channel)
                        .await
                        .unwrap();
                    let _wake = Wake::install(channel, || {});
                    assert_eq!(
                        accept(&shared, channel, FIRST).await,
                        Some(Intake::Accepted)
                    );
                    let front = mailbox
                        .v2_request(|slot| {
                            slot.as_ref()
                                .and_then(|owner| owner.front())
                                .ok_or("no waiting head".into())
                        })
                        .await
                        .unwrap();
                    let runtime = shared.clone();
                    let idle: Handoff = Arc::new(move |_| {
                        let runtime = runtime.clone();
                        Box::pin(async move {
                            if !starts {
                                return Err("front waits".into());
                            }
                            let http = Arc::new(Http::new("test"));
                            assert!(
                                note_intake_turn_started_current(
                                    &runtime,
                                    &http,
                                    channel,
                                    MessageId::new(FIRST),
                                    "test_start",
                                )
                                .await
                            );
                            Ok(())
                        })
                    });
                    let drive = owner_drive(
                        (mailbox, None),
                        (ProviderKind::Codex, channel.get()),
                        idle,
                        Some(shared.clone()),
                    );
                    let result = (drive.handoff)(front).await;
                    if starts {
                        assert_eq!(result, Ok(()));
                        assert_eq!(reactions(&shared, channel, FIRST), [('⏳', true)]);
                    } else {
                        assert_eq!(result, Err("front waits".into()));
                        assert_eq!(
                            reactions(&shared, channel, FIRST),
                            [('⏳', true), ('⏳', false), ('📬', true)]
                        );
                    }
                }
            },
            WAIT_CAP,
        )
        .await;
    }

    struct ReactionServer {
        http: Arc<Http>,
        started: Arc<tokio::sync::Notify>,
        allow_add: Arc<tokio::sync::Semaphore>,
        calls: Arc<Mutex<Vec<axum::http::Method>>>,
        server: tokio::task::AbortHandle,
    }

    impl ReactionServer {
        async fn start(overlap: bool) -> Self {
            use axum::{
                Router,
                extract::Request,
                http::{Method, StatusCode},
                response::IntoResponse,
            };
            use tokio::sync::{Notify, Semaphore};

            let started = Arc::new(Notify::new());
            let allow_add = Arc::new(Semaphore::new(usize::from(!overlap)));
            let calls = Arc::new(Mutex::new(Vec::new()));
            let app = Router::new().fallback({
                let (started, allow_add, calls) =
                    (started.clone(), allow_add.clone(), calls.clone());
                move |request: Request| {
                    let (started, allow_add, calls) =
                        (started.clone(), allow_add.clone(), calls.clone());
                    async move {
                        let method = request.method().clone();
                        let first = {
                            let mut calls = calls.lock().unwrap();
                            let first = !calls.contains(&method);
                            calls.push(method.clone());
                            first
                        };
                        if method == Method::PUT && first {
                            started.notify_one();
                            allow_add.acquire().await.unwrap().forget();
                        }
                        if !overlap && method == Method::DELETE && first {
                            return (
                                StatusCode::BAD_REQUEST,
                                axum::Json(json!({"code": 0, "message": "temporary error"})),
                            )
                                .into_response();
                        }
                        StatusCode::NO_CONTENT.into_response()
                    }
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let http = Arc::new(
                poise::serenity_prelude::HttpBuilder::new("test")
                    .proxy(format!("http://{}", listener.local_addr().unwrap()))
                    .ratelimiter_disabled(true)
                    .build(),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Self {
                http,
                started,
                allow_add,
                calls,
                server: server.abort_handle(),
            }
        }
    }

    impl Drop for ReactionServer {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    #[tokio::test]
    async fn early_hourglass_cancel_during_or_after_add_removes_it() {
        use axum::http::Method;

        let _root = TestRuntimeRootGuard::new();
        let _generation = allocate_and_publish_process_generation_for_tests(true);
        await_within(
            async {
                for (channel, overlap) in [(839_821, true), (839_822, false)] {
                    let channel = ChannelId::new(channel);
                    let shared = ready(channel).await;
                    let _wake = Wake::install(channel, || {});
                    let discord = ReactionServer::start(overlap).await;
                    shared
                        .turn_view_reconciler
                        .use_test_reaction_http(discord.http.clone());
                    let mut accepting = tokio::spawn({
                        let shared = shared.clone();
                        async move { accept(&shared, channel, FIRST).await }
                    });
                    if overlap {
                        discord.started.notified().await;
                    } else {
                        assert_eq!((&mut accepting).await.unwrap(), Some(Intake::Accepted));
                    }
                    let cancel =
                        queue_io::mailbox_cancel_all_waiting(&shared, &shared.provider, channel);
                    let (report, ()) = tokio::join!(cancel, async {
                        if overlap {
                            let mailbox = shared.mailbox(channel);
                            while mailbox
                                .v2_request(|slot| Ok(slot.as_ref().unwrap().front().is_some()))
                                .await
                                .unwrap()
                            {
                                tokio::task::yield_now().await;
                            }
                            discord.allow_add.add_permits(1);
                        }
                    });
                    assert_eq!(report.error, None);
                    assert_eq!(report.queued.len(), 1);
                    if overlap {
                        assert_eq!(accepting.await.unwrap(), Some(Intake::Accepted));
                    }
                    let mut expected = vec![Method::PUT, Method::DELETE];
                    if !overlap {
                        expected.push(Method::DELETE);
                    }
                    assert_eq!(*discord.calls.lock().unwrap(), expected);
                }
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test]
    async fn early_hourglass_handoff_return_settles_an_add_still_in_flight() {
        use crate::services::discord::queue_io::input_owner::early_pending::after_handoff;
        use axum::http::Method;

        let _root = TestRuntimeRootGuard::new();
        let _generation = allocate_and_publish_process_generation_for_tests(true);
        let channel = ChannelId::new(839_826);
        let _wake = Wake::install(channel, || {});
        await_within(
            async {
                let shared = ready(channel).await;
                let discord = ReactionServer::start(true).await;
                shared
                    .turn_view_reconciler
                    .use_test_reaction_http(discord.http.clone());
                let accepting = tokio::spawn({
                    let shared = shared.clone();
                    async move { accept(&shared, channel, FIRST).await }
                });
                discord.started.notified().await;
                let refusal = InputRefusal::not_sent(Tag::IdleUnobserved, "idle_unobserved");
                let handoff = after_handoff(
                    Some(shared.clone()),
                    channel.get(),
                    FIRST,
                    std::future::ready(Err(refusal.clone())),
                );
                // Poll the return path while Discord still holds the initial add.
                let (outcome, ()) = tokio::join!(biased; handoff, async {
                    discord.allow_add.add_permits(1);
                });
                assert_eq!(outcome, Err(refusal));
                assert_eq!(accepting.await.unwrap(), Some(Intake::Accepted));
                assert_eq!(
                    *discord.calls.lock().unwrap(),
                    [Method::PUT, Method::DELETE, Method::PUT]
                );
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test]
    async fn early_hourglass_channel_clear_removes_hourglass() {
        let _root = TestRuntimeRootGuard::new();
        let _generation = allocate_and_publish_process_generation_for_tests(true);
        let channel = ChannelId::new(839_823);
        let _wake = Wake::install(channel, || {});
        await_within(
            async {
                let shared = ready(channel).await;
                assert_eq!(
                    accept(&shared, channel, FIRST).await,
                    Some(Intake::Accepted)
                );
                let cleared = crate::services::discord::mailbox_clear_channel(
                    &shared,
                    &shared.provider,
                    channel,
                )
                .await;
                assert!(
                    cleared
                        .discarded_message_ids
                        .contains(&MessageId::new(FIRST))
                );
                assert_eq!(
                    reactions(&shared, channel, FIRST),
                    [('⏳', true), ('⏳', false)]
                );
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test]
    async fn early_hourglass_worker_wake_distinguishes_routed_live_and_drained_input() {
        use crate::services::cluster::intake_turn::IntakeExecution;
        use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

        let _root = TestRuntimeRootGuard::with_isolated_config();
        let _generation = allocate_and_publish_process_generation_for_tests(true);
        await_within(
            async {
                let http = Arc::new(Http::new("test"));
                for (channel, queued, expected) in [
                    (839_824, false, vec![('⏳', true)]),
                    (839_825, true, vec![]),
                ] {
                    let channel = ChannelId::new(channel);
                    let shared = ready(channel).await;
                    let (seen, kept) = (Arc::new(Mutex::new(None)), shared.clone());
                    let _wake = Wake::install(channel, {
                        let seen = seen.clone();
                        move || *seen.lock().unwrap() = Some(reactions(&kept, channel, FIRST))
                    });
                    let mut request = request(channel, FIRST);
                    request.reply_context = RetryPromptContext::for_routing(None, queued);
                    let result = crate::services::discord::execute_intake_turn_core(
                        &http,
                        &shared,
                        "test",
                        request,
                        Vec::new(),
                    )
                    .await
                    .unwrap();
                    assert_eq!(result, IntakeExecution::Executed);
                    assert_eq!(*seen.lock().unwrap(), Some(expected));
                }
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test]
    async fn early_hourglass_boot_clears_settled_empty_queue() {
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::discord::make_shared_data_for_tests_with_storage;
        use crate::services::discord::runtime_bootstrap::restore_queued_and_inflight_for_tests;
        use crate::services::discord::test_fixtures::discord_http::MockDiscord;
        use axum::http::Method;

        let _root = TestRuntimeRootGuard::with_isolated_config();
        let first_generation = allocate_and_publish_process_generation_for_tests(true);
        let channel = ChannelId::new(839_832);
        let _wake = Wake::install(channel, || {});
        await_within(
            async {
                let db = TestPostgresDb::create().await;
                let pool = db.connect_and_migrate().await;
                let before = ready_with(
                    make_shared_data_for_tests_with_storage(Some(pool.clone())),
                    channel,
                )
                .await;
                let discord = MockDiscord::start_with(Arc::new(|method, _| {
                    Some(if *method == Method::DELETE {
                        (400, json!({"code": 0, "message": "temporary error"}))
                    } else {
                        (204, json!(null))
                    })
                }))
                .await;
                before
                    .turn_view_reconciler
                    .use_test_reaction_http(discord.http.clone());
                assert_eq!(
                    accept(&before, channel, FIRST).await,
                    Some(Intake::Accepted)
                );
                let cancelled =
                    queue_io::mailbox_cancel_all_waiting(&before, &before.provider, channel).await;
                assert_eq!(cancelled.queued.len(), 1);
                assert_eq!(
                    discord
                        .calls_for(channel.get())
                        .iter()
                        .filter(|call| call.starts_with("DELETE "))
                        .count(),
                    3
                );
                assert!(
                    !crate::services::turn_orchestrator::v2_channels(
                        &before.provider,
                        &before.token_hash
                    )
                    .contains(&channel)
                );
                drop(before);
                drop(first_generation);
                let _next_generation = allocate_and_publish_process_generation_for_tests(true);
                let after = make_shared_data_for_tests();
                restore_queued_and_inflight_for_tests(&discord.http, &after, &after.provider).await;
                assert_eq!(reactions(&after, channel, FIRST), [('⏳', false)]);
                pool.close().await;
                db.drop().await;
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test]
    async fn early_hourglass_boot_clears_expired_front_and_keeps_started_input() {
        let _root = TestRuntimeRootGuard::with_isolated_config();
        let first_generation = allocate_and_publish_process_generation_for_tests(true);
        let channel = ChannelId::new(839_831);
        let _wake = Wake::install(channel, || {});
        await_within(
            async {
                let before = ready(channel).await;
                assert_eq!(
                    accept(&before, channel, FIRST).await,
                    Some(Intake::Accepted)
                );
                let http = Arc::new(Http::new("test"));
                assert!(
                    note_intake_turn_started_current(
                        &before,
                        &http,
                        channel,
                        MessageId::new(SECOND),
                        "test_start",
                    )
                    .await
                );
                before
                    .mailbox(channel)
                    .v2_request(|slot| {
                        let owner = slot.as_mut().ok_or("no owner")?;
                        let front = owner.front().ok_or("no waiting head")?;
                        owner.hold_readiness(&front, "bootstrap_wait", 1).map(drop)
                    })
                    .await
                    .unwrap();
                drop(before);
                drop(first_generation);
                let _next_generation = allocate_and_publish_process_generation_for_tests(true);
                let after = make_shared_data_for_tests();
                super::recover(&after, channel).await;
                assert_eq!(reactions(&after, channel, FIRST), [('⏳', false)]);
                assert!(reactions(&after, channel, SECOND).is_empty());
            },
            WAIT_CAP,
        )
        .await;
    }
}

fn tmux_test_turn<'a>(
    pool: Option<&'a sqlx::PgPool>,
    provider: &'a ProviderKind,
    host: &'a TurnHost,
    channel: u64,
    pane: Option<&'a str>,
    prompt: &'a str,
) -> StreamingTurn<'a> {
    StreamingTurn {
        pool,
        registration_origin: None,
        agy_foreground: None,
        shared: None,
        provider,
        prompt,
        session_id: None,
        working_dir: "/tmp",
        system_prompt: None,
        allowed_tools: &[],
        cancel: Arc::new(CancelToken::new()),
        codex_observation: None,

        tmux_session_name: pane,
        teardown: None,
        host,
        channel_id: channel,
        model: None,
        native_fast_mode: None,
        effort: None,
        codex_goals: None,
        compact_percent: None,
        compact_lower_bound_tokens: 0,
        compact_token_limit: None,
        dispatch_type: None,
        force_fresh: false,
        submission: None,
    }
}

async fn execute_cold_retry_for_test(
    mailbox: ChannelMailboxHandle,
    claim: FrontClaim,
    channel: u64,
    session: String,
) -> InputResult {
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    let (settled, answer) = tokio::sync::oneshot::channel();
    let cancel = Arc::new(CancelToken::new());
    let stop = cancel.clone();
    let task = tokio::task::spawn_blocking(move || {
        let prompt = claim.front().1.text.clone();
        let host = TurnHost::Tmux;
        let mut turn = tmux_test_turn(
            None,
            &ProviderKind::Claude,
            &host,
            channel,
            Some(&session),
            &prompt,
        );
        turn.cancel = cancel;
        let owner = OwnerTurn {
            mailbox,
            runtime: None,
            claim,
            settled,
            origin: InputOrigin::Discord,
            late: Default::default(),
            recovery: Default::default(),
            refusal: Default::default(),
        };
        let (sender, _receiver) = std::sync::mpsc::channel();
        execute_owned_typed(turn, sender, owner)
    });
    let result = await_within(answer, WAIT_CAP).await;
    // The fixture has no assistant output. End the response observer after local key settlement.
    stop.cancelled
        .store(true, std::sync::atomic::Ordering::Release);
    let finished = await_within(task, WAIT_CAP)
        .await
        .expect("cold turn panicked");
    result.unwrap_or(finished)
}

#[path = "owner_input_stop_gate_tests.rs"]
mod stop_gate;
