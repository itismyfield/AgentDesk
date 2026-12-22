//! The owner branch from `provider_dispatch::execute`: a real pane under a traced tmux, the
//! owner's actor, and what reached the pane read from the renderer's own record.
use super::super::StreamingTurn;
use super::*;
use crate::services::claude_tui::busy_inject::Timing;
use crate::services::claude_tui::input::submission::tests::{events, renderer_with, view, wait};
use crate::services::discord::queue_io::input_owner::admission::{
    AdmissionTicket, TurnBind, admit, exact_turn,
};
use crate::services::discord::queue_io::input_owner::drive::{Drive, Front, Handoff, claim_turn};
use crate::services::discord::queue_io::input_owner::refusal::Failure;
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
    ) -> Attempt {
        let claim = self
            .claim(&front)
            .ok_or_else(|| Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted")))?;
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
            .map_err(String::from)
    }

    /// As `execute`, answering the drive on `settled` and observing the AI turn with `until_done`.
    pub(super) fn execute_until(
        &self,
        claim: FrontClaim,
        (provider, phase, transcript): (ProviderKind, target::Phase, &Path),
        settled: Settled,
        until_done: Option<super::UntilDone>,
    ) -> Attempt {
        let mut owner = self.registration(&provider, phase, transcript, Execution::LocalTui);
        if until_done.is_some() {
            owner.until_done = until_done;
        }
        self.with_turn(&provider, Some(&self.name), |turn, sender| {
            execute_front(turn, sender, claim, owner, settled, super::super::drive)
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

    pub(super) fn with_turn<T>(
        &self,
        provider: &ProviderKind,
        pane: Option<&str>,
        run: impl FnOnce(
            StreamingTurn<'_>,
            std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
        ) -> T,
    ) -> T {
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
        let result = self.handoff(front, provider.clone(), *phase, &self.transcript());
        let _ = reply.send(result.clone());
        Some(result.map_err(String::from))
    }

    /// Content may have gone: the head stays, Unknown, and nothing is queued or sent again.
    pub(super) fn uncertain(&self) {
        let snapshot = self.snapshot();
        assert_eq!(snapshot["head_injection"]["phase"], "unknown", "{snapshot}");
        assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    }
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

/// The created pane's first prompt through the owner's launch hook: the driver's submit on the
/// target read from the created pane.
fn created_first_prompt(rig: &Rig) -> Result<(), String> {
    let hook = created(
        prepared_before_launch(rig),
        PROMPT.into(),
        (scope::Lineage::Created, None),
        (None, reply_once(None), LaunchAttempt::default()),
    );
    let _entered = rig.runtime.enter();
    submit_on_created_pane(hook, &rig.name, &rig.transcript())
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
        let hook = created(
            prepared_before_launch(self),
            PROMPT.into(),
            (scope::Lineage::Created, None),
            (None, reply_once(None), LaunchAttempt::default()),
        );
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
    use crate::services::turn_orchestrator::pending_queue_file_path;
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

#[test]
fn herdr_cold_start_preserves_no_key_proof_through_owned_launch_and_settlement() {
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::claude_tui::{guarded_outcome::SubmissionError, input::PreparationHold};
    use crate::services::discord::queue_io::input_owner::ingress::Hold;
    use crate::services::herdr_launch::HerdrLaunchEndpoint;
    use crate::services::provider::{
        cancel_token_claude_interrupt::HerdrSubmission, herdr_before_start,
    };
    use crate::services::turn_host::HerdrTurnPlan;
    use crate::services::turn_orchestrator::pending_queue_file_path;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .unwrap();
    let entered = runtime.enter();
    let provider = ProviderKind::Claude;
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let host = TurnHost::Herdr(Box::new(HerdrTurnPlan {
        endpoint: HerdrLaunchEndpoint {
            execution_node: "fixture".into(),
            config_key: "fixture".into(),
            socket_addr: "fixture.sock".into(),
            herdr_session: "fixture".into(),
        },
        row: None,
        bootstrap: false,
    }));

    for (channel, modal) in [(7_272_651, false), (7_272_652, true)] {
        let name = format!("owned-cold-{channel}");
        let id = ChannelId::new(channel);
        let mailbox = shared.mailbox(id);
        let message_id = synthetic_id(channel);
        let original = serde_json::from_value(json!({
            "author_id": 7, "channel_id": channel, "message_id": message_id, "text": PROMPT,
            "queued_generation": 1, "source_message_ids": [message_id]
        }))
        .unwrap();
        let (front, claim) = runtime.block_on(async {
            let path = pending_queue_file_path(&provider, &shared.token_hash, id).unwrap();
            mailbox
                .v2_adopt(path, shared.token_hash.clone())
                .await
                .unwrap();
            mailbox
                .v2_admit_ticket(original, name.clone())
                .await
                .unwrap();
            let front = mailbox
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().unwrap();
                    assert!(owner.grant_front(&front)?);
                    Ok(front)
                })
                .await
                .unwrap();
            let claim = claim_turn(&mailbox, message_id, &front)
                .await
                .unwrap()
                .unwrap();
            (front, claim)
        });
        let owner = Registration::observed(
            mailbox.clone(),
            ("claude", InputOrigin::Discord, false),
            (&host, &name, None),
            &front.1,
            None,
        )
        .unwrap();
        let turn = tmux_test_turn(None, &provider, &host, channel, Some(&name), PROMPT);
        let state = turn.cancel.prepare_herdr_interrupt(
            provider.clone(),
            &HostedOwner {
                provider: "claude".into(),
                discord_token_hash: shared.token_hash.clone(),
                channel_id: channel.to_string(),
                logical_key: name.clone(),
                owner_node: "fixture".into(),
                runtime_root: "/fixture".into(),
            },
        );
        let (settled, mut answer) = tokio::sync::oneshot::channel();
        let result = execute_front(
            turn,
            std::sync::mpsc::channel().0,
            claim,
            owner,
            settled,
            |turn, _| {
                let hook = scope::launch_hook().expect("the cold route handed its launch over");
                if !modal {
                    return Err("opaque launch error before reserve".into());
                }
                let target = json!({"host": "herdr", "owner": name, "root": "/fixture",
                                "execution_nonce": format!("{channel:032x}")});
                let source = json!({"kind": "pre_source", "expected_session_id": null,
                                "expected_transcript": null, "binding_watermark": null});
                let logical = name.clone();
                let submit = Box::new(move |frame: String| {
                    assert_eq!(frame, PROMPT);
                    let mut input = state.submission.lock().unwrap();
                    assert!(state.prepare_input(&mut input));
                    state.finish_input(&mut input, HerdrSubmission::Unsubmitted, true);
                    scope::vetoed("fixture has an open dialog, with no key sent");
                    let mut hold = PreparationHold::before_for_test(
                        &logical,
                        "herdr_composer_not_ready",
                        "dialog shown".into(),
                    );
                    hold.modal = true;
                    Err(SubmissionError::Held(hold))
                });
                let result = hook(
                    scope::Lineage::Created,
                    target,
                    source,
                    Some("fixture.sock#pane".into()),
                    submit,
                );
                assert!(herdr_before_start::ended_untouched(&turn.cancel));
                assert_eq!(
                    answer.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                );
                result
            },
        );
        assert_eq!(answer.try_recv().unwrap(), result);
        let error = result.as_ref().unwrap_err();
        assert!(error.proof().surely_unsent());
        if modal {
            assert_eq!(Hold::from_refusal(error.proof()), Some(Hold::Dialog));
            runtime.block_on(held_effects::settle(
                (&shared, &provider),
                &mailbox,
                channel,
                &front,
                &result,
            ));
            assert_eq!(held_effects::spy::seen(channel), (1, 1));
        } else {
            assert_eq!(error.as_str(), "NotSent(\"owner_start_failed\")");
        }
    }
    drop(entered);
}

#[path = "owner_input_idle_tests.rs"]
pub(super) mod idle;

#[path = "owner_input_rollback_tests.rs"]
pub(in super::super) mod rollback;

#[path = "owner_start_failure_tests.rs"]
mod start_failure;

#[path = "owner_input_settled_front_tests.rs"]
mod settled_front;

fn tmux_test_turn<'a>(
    pool: Option<&'a sqlx::PgPool>,
    provider: &'a ProviderKind,
    host: &'a TurnHost,
    channel: u64,
    pane: Option<&'a str>,
    prompt: &'a str,
) -> StreamingTurn<'a> {
    StreamingTurn {
        #[cfg(unix)]
        native_context: None,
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
) -> Result<(), Failure> {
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
        execute_owned(turn, sender, owner)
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

impl OwnerTurn {
    pub(in super::super) async fn recover_dead_for_test(
        shared: &Shared,
        channel: ChannelId,
        context: &Value,
    ) {
        let _ =
            super::start_wait::recover_dead(shared, channel, context, &Default::default()).await;
    }
}

#[path = "owner_input_stop_gate_tests.rs"]
mod stop_gate;

#[tokio::test]
async fn next_turn_owner_wait_does_not_spend_the_grant_or_expire_the_input() {
    use crate::services::discord::queue_io::input_owner::admission::{
        Admission, admit_with_context,
    };
    use crate::services::discord::queue_io::input_owner::routine::synthetic_original;
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let channel = ChannelId::new(7_272_613);
    let other = Arc::new(CancelToken::new());
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(channel);
    let provider = ProviderKind::Claude;
    mailbox
        .v2_adopt(dir.path().join("queue.json"), "next-turn".into())
        .await
        .unwrap();
    assert!(
        mailbox
            .try_start_turn(other, UserId::new(7), MessageId::new(99))
            .await
    );
    let (original, ticket) = synthetic_original(
        "discord:7272613:800000000000000613",
        channel.get(),
        "own next turn",
        1,
    )
    .unwrap();
    assert!(matches!(
        admit_with_context(
            &mailbox,
            &original,
            ticket,
            json!({
                "origin":"headless","metadata":{"interrupt_policy":"queue_next_turn"}
            })
        )
        .await,
        Admission::Accepted(_)
    ));
    let grant = |at| {
        mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            assert!(owner.grant_front(&front)?);
            owner.open_episode(&front, at);
            Ok(front)
        })
    };
    let offered = grant(100).await.unwrap();
    let result = hand_busy(
        (mailbox.clone(), None),
        provider.clone(),
        (channel.get(), offered),
        None,
    )
    .await;
    assert_eq!(
        result.unwrap_err().as_str(),
        "delegation_waits_for_next_turn"
    );
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            assert!(!owner.front_outstanding());
            assert!(owner.deadline_due().is_none());
            owner.tick(1_200_000)
        })
        .await
        .unwrap();
    mailbox
        .finish_turn(QueuePersistenceContext::new(&provider, "next-turn", None))
        .await;
    let ready = grant(1_200_001).await.unwrap();
    assert_eq!(ready.1.message_id, original.message_id);
}
