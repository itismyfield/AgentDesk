use crate::services::session_host::TmuxSourceAuthority;
use std::io;
use std::path::Path;

use super::*;
use crate::services::claude_tui::source_verify::{
    self, ClaudeHookSource, OpenedTranscript, SourceHistory, SourceRejection, SourceVerdict,
};
use crate::services::tui_prompt_dedupe::binding_context::{
    SpawnNonceMarker, observe_spawn_nonce_marker,
};
use binding_events::{BindingCause, Committed, SourceId};

#[derive(Clone, Debug)]
pub enum Record {
    Stat,
    Verified(SourceId),
    AwaitFirst,
    Exact(SourceId),
    RestoreLogged(SourceId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Persisted {
    Logged,
    AwaitingExact,
    Anomaly,
    Recheck,
}

impl Persisted {
    pub fn published(self) -> bool {
        matches!(self, Self::Logged | Self::AwaitingExact)
    }
}

impl Record {
    pub(crate) fn persist(&self, proposal: &Proposal) -> io::Result<Persisted> {
        let persisted = |committed| match committed {
            Committed::Appended | Committed::Unchanged => Persisted::Logged,
            Committed::Stale => Persisted::AwaitingExact,
            Committed::Anomaly => Persisted::Anomaly,
            Committed::Recheck => Persisted::Recheck,
        };
        match self {
            Self::Stat
                if proposal.provider == "claude" && proposal.cause == CauseSource::Launch =>
            {
                binding_events::record_claude_launch(proposal).map(persisted)
            }
            Self::Stat => binding_events::record_source(proposal).map(persisted),
            Self::Verified(source) if binding_events::codex::source_file_matches(source) => {
                binding_events::record_verified(proposal, source).map(persisted)
            }
            Self::Verified(_) => binding_events::judge_moved(proposal).map(persisted),
            Self::AwaitFirst => Ok(Persisted::AwaitingExact),
            Self::Exact(source) if binding_events::codex::source_file_matches(source) => {
                binding_events::record_verified(proposal, source).map(|committed| match committed {
                    Committed::Appended | Committed::Unchanged => Persisted::Logged,
                    Committed::Anomaly => Persisted::Anomaly,
                    Committed::Stale | Committed::Recheck => Persisted::Recheck,
                })
            }
            Self::RestoreLogged(source)
                if proposal.session_id == Some(source.session_id.as_str())
                    && Path::new(proposal.path) == source.path
                    && binding_events::codex::source_file_matches(source) =>
            {
                Ok(Persisted::Logged)
            }
            Self::Exact(_) | Self::RestoreLogged(_) => Ok(Persisted::Recheck),
        }
    }

    pub(crate) fn unlogged(&self) -> Persisted {
        match self {
            Self::Stat => Persisted::Logged,
            Self::Verified(_) | Self::AwaitFirst => Persisted::AwaitingExact,
            Self::Exact(_) | Self::RestoreLogged(_) => Persisted::Recheck,
        }
    }
}

enum Checked {
    Bound(Option<SourceId>),
    Verified(SourceId),
    Waiting,
    Recheck,
    Refused(AdoptSkip, &'static str),
}

pub(super) struct Candidate<'a> {
    pub proposal: Option<Proposal<'a>>,
    pub tmux_session: &'a str,
    pub bound: &'a TuiRuntimeBinding,
    pub root: &'a Path,
    pub command_session_id: &'a str,
    pub payload_session_id: &'a str,
    pub hook: &'a HookSignal,
    pub opened: &'a io::Result<OpenedTranscript>,
}

impl Candidate<'_> {
    fn promote_registered(&self) -> io::Result<()> {
        let Some(proposal) = self.proposal.as_ref() else {
            return Ok(());
        };
        let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(self.tmux_session) else {
            return Ok(());
        };
        let Some(registered) = binding_events::unverified_current_source(
            proposal.channel_id,
            self.tmux_session,
            &nonce,
        )?
        else {
            return Ok(());
        };
        if registered.session_id != self.payload_session_id
            || registered.path != Path::new(&self.bound.output_path)
        {
            return Ok(());
        }
        let (Checked::Verified(source), _) = self.check()? else {
            return Ok(());
        };
        if source != registered {
            return Ok(());
        }
        #[cfg(test)]
        after_check();
        if binding_events::codex::source_file_matches(&source) {
            let mut proposal = *proposal;
            if matches!(proposal.cause, CauseSource::Hook(BindingCause::Unknown)) {
                proposal.cause = CauseSource::Hook(BindingCause::SameSessionVerified);
            }
            binding_events::record_verified(&proposal, &source)?;
        }
        Ok(())
    }

    pub(super) fn judge(
        &self,
        failure: &mut Option<BindingPersistError>,
        skip: &mut Option<AdoptSkip>,
        refresh: bool,
    ) -> bool {
        let (tmux, payload, proposal) = (
            self.tmux_session,
            self.payload_session_id,
            self.proposal.as_ref(),
        );
        let candidate = self.hook.transcript_path.as_deref().unwrap_or_default();
        let current = refresh && self.bound.session_id.as_deref() == Some(payload);
        let reassert = current && candidate == self.bound.output_path;
        let refreshed = proposal.copied().filter(|_| reassert).map(|mut proposal| {
            proposal.cause = CauseSource::Hook(BindingCause::SameSessionVerified);
            proposal
        });
        let proposal = refreshed.as_ref().or(proposal);
        let unlogged = proposal.is_none().then_some(AdoptSkip::NoChannel);
        let persist_error = |error| BindingPersistError {
            tmux_session: tmux.to_owned(),
            error,
        };
        let reject = |reason: &str| match proposal
            .map_or(Ok(true), |p| binding_events::record_rejected(p, reason))
        {
            Err(error) => {
                tracing::warn!(tmux, kind = "rejected", %error, "binding event audit record not persisted");
                false
            }
            Ok(logged) => logged,
        };
        let wait = |failure: &mut Option<BindingPersistError>| {
            *failure = proposal
                .map(binding_events::record_pending)
                .and_then(Result::err)
                .map(persist_error);
            false
        };
        *skip = Some(AdoptSkip::HistoryUnreadable);
        let (checked, reclaimable) = match self.check_path(current) {
            Err(error) => {
                tracing::warn!(tmux, %error, "binding event log unreadable; hook retried");
                return false;
            }
            Ok(judged) => judged,
        };
        let source = match checked {
            Checked::Bound(Some(source)) if reassert => source,
            Checked::Bound(pin) => {
                *skip = unlogged;
                if let (true, Some(pin), Some(p)) = (reclaimable, pin, proposal) {
                    self.log_reclaim(p, &pin);
                }
                return true;
            }
            Checked::Verified(source) => source,
            Checked::Waiting => {
                *skip = unlogged;
                return wait(failure);
            }
            Checked::Recheck => {
                *skip = Some(AdoptSkip::SourceUnreadable);
                return false;
            }
            Checked::Refused(refusal, reason) => {
                *skip = Some(refusal);
                let published_at = self.hook.published_at.map(|t| t.to_rfc3339());
                match (reject(reason), refusal) {
                    (true, AdoptSkip::ResumeConflict) => tracing::error!(
                        tmux,
                        payload,
                        candidate,
                        ?published_at,
                        source_unresolved = true,
                        "Claude return to a left session not proven; nothing adopted"
                    ),
                    (true, _) => tracing::warn!(
                        tmux,
                        payload,
                        candidate,
                        reason,
                        "Claude hook source refused"
                    ),
                    (false, _) => {}
                }
                return false;
            }
        };
        *skip = unlogged;
        #[cfg(test)]
        after_check();
        #[cfg(unix)]
        let waiting = proposal
            .is_some_and(|p| binding_events::pending_seq(p.channel_id, tmux, payload).is_some());
        let recorded = match (
            proposal,
            binding_events::codex::source_file_matches(&source),
        ) {
            (None, true) => None,
            (None, false) => return wait(failure),
            (Some(p), true) => Some(binding_events::record_verified(p, &source)),
            (Some(p), false) => Some(binding_events::judge_moved(p)),
        };
        match recorded {
            Some(Err(error)) => {
                tracing::error!(
                    tmux,
                    payload,
                    %error,
                    "binding event log append failed; Claude continuation not adopted"
                );
                *failure = Some(persist_error(error));
                false
            }
            Some(Ok(Committed::Anomaly)) => {
                *skip = Some(AdoptSkip::SourceAnomaly);
                false
            }
            Some(Ok(Committed::Recheck)) => {
                *skip = Some(AdoptSkip::SourceUnreadable);
                false
            }
            Some(Ok(Committed::Stale)) => wait(failure),
            Some(Ok(committed)) => {
                #[cfg(unix)]
                if committed == Committed::Appended
                    && waiting
                    && proposal.is_some_and(|p| {
                        p.session_id == self.bound.session_id.as_deref()
                            && p.path == self.bound.output_path
                            && binding_events::pending_seq(p.channel_id, tmux, payload).is_none()
                    })
                {
                    crate::services::tui_prompt_dedupe::observer_publication::binding_published(
                        tmux.to_owned(),
                        self.bound.clone(),
                    );
                }
                #[cfg(not(unix))]
                let _ = committed;
                if let (true, Some(p)) = (reclaimable, proposal) {
                    self.log_reclaim(p, &source);
                }
                true
            }
            _ => true,
        }
    }

    fn log_reclaim(&self, proposal: &Proposal, source: &SourceId) -> bool {
        match binding_events::record_reclaim(proposal, source) {
            Ok(appended) => appended,
            Err(error) => {
                tracing::warn!(tmux = self.tmux_session, %error, "Claude prompt reclaim not logged");
                false
            }
        }
    }

    pub(super) fn reclaim(&self) -> bool {
        let (Some(proposal), Ok((checked, true))) = (self.proposal.as_ref(), self.check()) else {
            return false;
        };
        match checked {
            Checked::Bound(Some(source)) => self.log_reclaim(proposal, &source),
            Checked::Verified(source) => {
                let pinned = binding_events::codex::source_file_matches(&source)
                    && binding_events::record_verified(proposal, &source)
                        .is_ok_and(|c| matches!(c, Committed::Appended | Committed::Unchanged));
                pinned && self.log_reclaim(proposal, &source)
            }
            _ => false,
        }
    }

    fn reclaimable(&self, history: &SourceHistory) -> bool {
        use crate::services::claude_tui::hook_server::HookEventKind;
        let prompt = HookEventKind::from_path(&self.hook.event) == HookEventKind::UserPromptSubmit;
        let complete = history.complete;
        let waiting =
            (history.awaiting.as_ref()).is_some_and(|w| w.session != self.payload_session_id);
        prompt && complete && waiting
    }

    fn check(&self) -> io::Result<(Checked, bool)> {
        self.check_path(false)
    }

    fn check_path(&self, refresh: bool) -> io::Result<(Checked, bool)> {
        let (bound, payload) = (self.bound, self.payload_session_id);
        let candidate = self.hook.transcript_path.as_deref().unwrap_or_default();
        let bound_session = bound.session_id.clone().unwrap_or_default();
        let nonce = match observe_spawn_nonce_marker(self.tmux_session) {
            SpawnNonceMarker::Known(nonce) => Some(nonce),
            _ => None,
        };
        let (pinned, history) = match &self.proposal {
            Some(p) => {
                binding_events::claude_history_at(p.channel_id, p.tmux_session, nonce.as_deref())?
            }
            None => (None, SourceHistory::default()),
        };
        let (pin, pinned_at) = pinned.unzip();
        if refresh
            && pin
                .as_ref()
                .is_some_and(|pin| pin.path != Path::new(candidate))
        {
            let since = history
                .current
                .as_ref()
                .map(|visit| visit.since.unwrap_or(visit.seen));
            if !history.complete
                || !self
                    .hook
                    .published_at
                    .zip(since)
                    .is_some_and(|(hook, since)| hook > since)
            {
                return Ok((refused(SourceRejection::Regression), false));
            }
        }
        let pin = pin.filter(|pin| {
            pin.session_id == bound_session
                && pin.path == Path::new(&bound.output_path)
                && (!refresh || pin.path == Path::new(candidate))
        });
        let pinned_at = pinned_at.flatten();
        let source = ClaudeHookSource::from_signal(payload, self.hook, candidate.into());
        if let Err(error) = self.opened {
            tracing::warn!(candidate, %error, "Claude transcript unreadable; judged against its pin");
        }
        let opened = self.opened.as_ref();
        let verdict = source_verify::verify_claude_source(
            &source,
            self.root,
            opened,
            &bound_session,
            (pin.as_ref(), pinned_at),
            &history,
        );
        let reclaimable = self.reclaimable(&history);
        let checked = match verdict {
            SourceVerdict::Current => Checked::Bound(pin),
            SourceVerdict::Confirm(source) | SourceVerdict::Rotate(source)
                if !may_be_tui_transcript(&source.path) =>
            {
                refused(SourceRejection::NotTuiTranscript)
            }
            SourceVerdict::Confirm(source) | SourceVerdict::Rotate(source) => {
                match source.source_id() {
                    Some(id) => Checked::Verified(id),
                    None => refused(SourceRejection::IdentityUnavailable),
                }
            }
            SourceVerdict::Pending => Checked::Waiting,
            SourceVerdict::Recheck => Checked::Recheck,
            SourceVerdict::PendingConflict => {
                Checked::Refused(AdoptSkip::ResumeConflict, "resume_conflict")
            }
            SourceVerdict::Rejected(rejection) => refused(rejection),
            SourceVerdict::Anomaly => Checked::Refused(AdoptSkip::SourceAnomaly, "source_anomaly"),
        };
        Ok((checked, reclaimable))
    }
}

pub fn reclaim_with_current_prompt(
    authority: &TmuxSourceAuthority<'_>,
    session_id: &str,
    hook: &HookSignal,
) -> io::Result<bool> {
    observe_current_claude_hook(authority, session_id, hook, false, &mut None)
}

pub(crate) fn observe_current_claude_hook(
    authority: &TmuxSourceAuthority<'_>,
    session_id: &str,
    hook: &HookSignal,
    refresh: bool,
    skip: &mut Option<AdoptSkip>,
) -> io::Result<bool> {
    observe_current_claude_hook_with(authority, session_id, hook, refresh, skip, || {})
}

pub(crate) fn observe_current_claude_hook_with(
    authority: &TmuxSourceAuthority<'_>,
    session_id: &str,
    hook: &HookSignal,
    refresh: bool,
    skip: &mut Option<AdoptSkip>,
    after_path_check: impl FnOnce(),
) -> io::Result<bool> {
    let session_id = session_id.trim();
    let payload_path = hook.transcript_path.as_deref().map(str::trim);
    let Some(payload_path) = payload_path
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
    else {
        return Ok(false);
    };
    let opened = source_verify::observe_transcript(&payload_path);
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    state.purge_expired();
    let key = PromptKey::new("claude", session_id);
    let Some((tmux, binding)) = AdoptSkip::bound_pane(&state, &key, skip) else {
        return Ok(false);
    };
    *skip = None;
    if tmux != authority.session() {
        return Ok(false);
    }
    let bound = binding.value.clone();
    let claude = bound.runtime_kind == RuntimeHandoffKind::ClaudeTui;
    let output = PathBuf::from(&bound.output_path);
    let (true, Some(true), Some(root)) = (
        claude,
        bound.session_id.as_deref().map(|bound| bound == session_id),
        output.parent().and_then(Path::parent),
    ) else {
        return Ok(false);
    };
    let candidate = source_verify::normalize_payload_path(root, &payload_path);
    let candidate = candidate.display().to_string();
    let hook = &HookSignal {
        transcript_path: Some(candidate.clone()),
        ..hook.clone()
    };
    let channel_id = state.channel_by_tmux.get(&tmux).map(|e| e.value);
    let Some(channel_id) = channel_id.filter(|id| *id != 0) else {
        *skip = Some(AdoptSkip::ChannelNotRestored);
        return Ok(false);
    };
    let proposal = Proposal {
        channel_id,
        provider: "claude",
        tmux_session: &tmux,
        session_id: Some(session_id),
        path: &candidate,
        replaced: Some((&bound.output_path, bound.session_id.as_deref())),
        cause: CauseSource::Hook(hook.cause()),
        hook: Some(hook),
    };
    let candidate = Candidate {
        proposal: Some(proposal),
        tmux_session: &tmux,
        bound: &bound,
        root,
        command_session_id: session_id,
        payload_session_id: session_id,
        hook,
        opened: &opened,
    };
    candidate.promote_registered()?;
    let source = if refresh
        && binding_events::pinned_source(channel_id, &tmux)?
            .is_some_and(|pin| pin.session_id == session_id && pin.path == output)
    {
        match candidate.check_path(true)?.0 {
            Checked::Verified(source) | Checked::Bound(Some(source)) => Some(source),
            Checked::Recheck => {
                return Err(io::Error::other("Claude transcript refresh unreadable"));
            }
            _ => None,
        }
    } else {
        None
    };
    if let Some(source) = source {
        after_path_check();
        if !binding_events::codex::source_file_matches(&source) {
            return Err(io::Error::other("Claude transcript changed during refresh"));
        }
        let mut proposal = proposal;
        let moved = source.path != output;
        if !moved {
            proposal.cause = CauseSource::Hook(BindingCause::SameSessionVerified);
        }
        if matches!(
            binding_events::record_verified(&proposal, &source)?,
            Committed::Anomaly | Committed::Recheck | Committed::Stale
        ) {
            return Err(io::Error::other("Claude transcript refresh was superseded"));
        }
        if moved {
            let runtime = state.runtime_by_tmux.get_mut(&tmux).ok_or_else(|| {
                io::Error::other("Claude pane binding disappeared during refresh")
            })?;
            let _ = switch_transcript(&tmux, runtime, session_id, proposal.path);
            authority.invalidate();
            return Ok(false);
        }
    }
    Ok(candidate.reclaim())
}

pub(super) fn switch_transcript(
    tmux: &str,
    binding: &mut TimedValue<TuiRuntimeBinding>,
    session: &str,
    path: &str,
) -> Option<String> {
    super::super::session_rotation::record_claude_session_rotation(
        super::super::session_rotation::ClaudeSessionRotation {
            tmux_session_name: tmux.to_owned(),
            old_session_id: binding.value.session_id.clone(),
            new_session_id: session.to_owned(),
            selector_followed: false,
            left_session_ids: Vec::new(),
        },
    );
    binding.value.output_path = path.to_owned();
    binding.value.relay_output_path = None;
    binding.value.last_offset = 0;
    binding.value.relay_last_offset = None;
    binding.recorded_at = Instant::now();
    binding.value.session_id.replace(session.to_owned())
}

fn refused(rejection: SourceRejection) -> Checked {
    let reason = match rejection {
        SourceRejection::InvalidSessionId => "invalid_session_id",
        SourceRejection::NotTopLevelTranscript => "not_top_level_transcript",
        SourceRejection::FirstRecordMismatch => "first_record_mismatch",
        SourceRejection::IdentityUnavailable => "identity_unavailable",
        SourceRejection::Regression => "regression",
        SourceRejection::UnprovenStart => "unproven_start",
        SourceRejection::NotTuiTranscript => "not_tui_transcript",
    };
    Checked::Refused(AdoptSkip::SourceRejected(rejection), reason)
}

fn may_be_tui_transcript(path: &Path) -> bool {
    use crate::services::claude_tui::transcript_tail::{
        ClaudeTranscriptEntrypoint, claude_transcript_entrypoint,
    };
    matches!(
        claude_transcript_entrypoint(path),
        ClaudeTranscriptEntrypoint::Interactive | ClaudeTranscriptEntrypoint::NotYetRecorded
    )
}

pub(super) mod exports {
    pub(crate) use super::observe_current_claude_hook;
    pub use super::{Persisted, Record, reclaim_with_current_prompt};

    #[cfg(test)]
    pub(crate) mod refresh_observation {
        pub(crate) use super::super::observe_current_claude_hook_with;
    }

    #[cfg(test)]
    thread_local! {
        pub(crate) static AFTER_CHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    #[cfg(test)]
    pub(crate) fn after_check() {
        if let Some(seam) = AFTER_CHECK.with_borrow_mut(Option::take) {
            seam();
        }
    }
}
