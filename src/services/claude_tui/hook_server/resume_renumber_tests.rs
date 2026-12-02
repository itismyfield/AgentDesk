//! A Herdr resume after a host reboot renumbered the pinned transcript's device: the resumed start
//! is logged under the new execution and answered; only an earlier boot's pin may be renumbered.

use super::*;
use crate::services::claude_tui::source_verify::boot_time_for_tests;
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, CapturedContext, HookBindingEnvelope, PreparedIncarnation,
};
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingCause, CauseSource, Committed, Proposal, SourceId, forget_channel_for_tests,
    pinned_source, record_rejected, record_verified,
};
use crate::services::tui_prompt_dedupe::{
    AFTER_CHECK, admit_herdr_execution, install_herdr_execution,
    register_launched_tmux_runtime_binding, release_herdr_execution,
};
use chrono::{DateTime, Utc};
use std::os::unix::fs::MetadataExt;

/// Channel `CHANNEL`'s pane, its session S, and the Herdr execution A that pinned S.
struct Reboot {
    ingress: Ingress,
    tmux: String,
    s: String,
    path: PathBuf,
    a: String,
    _context: (tempfile::TempDir, [crate::config::TestEnvVarGuard; 2]),
}

const CHANNEL: u64 = 7_641;

impl Reboot {
    /// Execution A launches S and a check pins it verified, as a bound Herdr pane's log holds it.
    fn bound() -> Self {
        let context = crate::services::tui_prompt_dedupe::binding_context::tests::fixture();
        let ingress = Ingress::new();
        let (tmux, s) = (format!("renumber-resume-{}", uuid()), uuid());
        let path = ingress.transcript(&s);
        register_tmux_channel(&tmux, CHANNEL);
        register_provider_session("claude", &s, &tmux);
        let mut reboot = Self {
            ingress,
            tmux,
            s,
            path,
            a: String::new(),
            _context: context,
        };
        reboot.a = reboot.launch("fresh").execution_nonce;
        let path = reboot.path.display().to_string();
        let proposal = Proposal {
            channel_id: CHANNEL,
            provider: "claude",
            tmux_session: &reboot.tmux,
            session_id: Some(&reboot.s),
            path: &path,
            replaced: None,
            cause: CauseSource::Observed,
            hook: None,
        };
        let pinned = record_verified(&proposal, &reboot.identity()).unwrap();
        assert_eq!(pinned, Committed::Appended);
        assert_eq!(reboot.pin(), Some(reboot.identity()), "A pinned S verified");
        reboot
    }

    /// A Herdr launch of S in `mode` on the pane: its context, nonce marker, listing and binding.
    fn launch(&self, mode: &str) -> BindingContext {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let context = BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: Utc::now(),
            execution_nonce: nonce.clone(),
            tmux_session: self.tmux.clone(),
            channel_id: Some(CHANNEL),
            owner_runtime_root: crate::services::tmux_common::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: Some(self.s.clone()),
            launch_mode: mode.into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        };
        PreparedIncarnation::create(context.clone()).unwrap();
        let marker = crate::services::tmux_common::session_temp_path(&self.tmux, "spawn_nonce");
        fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
        fs::write(marker, &nonce).unwrap();
        install_herdr_execution(&self.tmux, &nonce);
        admit_herdr_execution(&self.tmux, &nonce);
        register_launched_tmux_runtime_binding(&self.tmux, claude(&self.path, &self.s));
        context
    }

    fn hook(&self, event: &str, payload: &Value, context: Option<&BindingContext>) -> u16 {
        let envelope = context.map(|context| {
            let context = CapturedContext::Captured(context.clone().into());
            let observed = Default::default();
            HookBindingEnvelope { context, observed }.encode().unwrap()
        });
        let uri = format!("/hooks/claude/{event}?session_id={}", self.s);
        let id = uuid();
        (self.ingress)
            .send_envelope(&uri, payload, Some(&id), envelope.as_deref())
            .0
    }

    /// B's resumed SessionStart of S, as its relay sends it.
    fn resumed_start(&self, b: &BindingContext) -> u16 {
        let payload = self.ingress.payload(&self.s, Some("resume"));
        self.hook("SessionStart", &payload, Some(b))
    }

    /// S's transcript as a stat finds it now.
    fn identity(&self) -> SourceId {
        identity(&self.s, &self.path)
    }

    fn pin(&self) -> Option<SourceId> {
        pinned_source(CHANNEL, &self.tmux).unwrap()
    }

    /// A reboot as the log sees it: every record of S names another device, and the process
    /// forgets the channel. Returns the boot time that follows every record so far.
    fn renumber(&self) -> DateTime<Utc> {
        reboot(&self.ingress, self.identity().dev)
    }
}

/// `session`'s transcript at `path` as a stat finds it now.
fn identity(session: &str, path: &std::path::Path) -> SourceId {
    let meta = fs::metadata(path).unwrap();
    let (session_id, path) = (session.to_owned(), path.to_path_buf());
    let (dev, ino) = (meta.dev(), meta.ino());
    SourceId {
        session_id,
        path,
        dev,
        ino,
    }
}

/// A reboot as `CHANNEL`'s log sees it: every record of device `dev` names another device, and the
/// process forgets the channel. Returns the boot time that follows every record so far.
fn reboot(ingress: &Ingress, dev: u64) -> DateTime<Utc> {
    let log = (ingress._root.path())
        .join(crate::services::tui_prompt_dedupe::binding_events::BINDING_EVENTS_DIR)
        .join(format!("{CHANNEL}.log"));
    let (real, moved) = (format!("\"dev\":{dev},"), format!("\"dev\":{},", dev + 1));
    let body = fs::read_to_string(&log).unwrap();
    assert!(body.contains(&real), "{body}");
    fs::write(&log, body.replace(&real, &moved)).unwrap();
    forget_channel_for_tests(CHANNEL);
    std::thread::sleep(std::time::Duration::from_millis(2));
    let boot = Utc::now();
    std::thread::sleep(std::time::Duration::from_millis(2));
    boot
}

#[test]
fn a_herdr_resume_after_a_reboot_renumbered_the_pinned_transcript_is_logged_and_answered() {
    let pane = Reboot::bound();
    let boot = pane.renumber();
    let _boot = boot_time_for_tests(Some(boot));
    release_herdr_execution(&pane.tmux, &pane.a);
    let b = pane.launch("resume");
    assert_eq!(pane.resumed_start(&b), 202, "B's resumed start is answered");
    let log = events(CHANNEL);
    let start = log.last().unwrap();
    assert_eq!(
        start.execution_nonce.as_deref(),
        Some(b.execution_nonce.as_str())
    );
    assert_eq!(start.cause, BindingCause::Resume);
    assert_eq!(start.new, BindingTarget::Source(pane.identity()));
    assert_eq!(pane.pin(), Some(pane.identity()), "re-pinned verified");
    let bound = runtime_binding_for_tmux_session(&pane.tmux).and_then(|b| b.session_id);
    assert_eq!(
        bound.as_deref(),
        Some(pane.s.as_str()),
        "the pane is attached to S"
    );

    assert_eq!(pane.resumed_start(&b), 202, "a resend");
    assert_eq!(events(CHANNEL).len(), log.len(), "no second re-pin");
    forget_channel_for_tests(CHANNEL);
    assert_eq!(
        pane.pin(),
        Some(pane.identity()),
        "the re-pin is in the log"
    );
}

