use super::*;
use crate::services::agent_protocol::{CodexTurnError, NativeTerminalKind, StreamMessage};
use crate::services::discord::inflight::store::persist_under_lock_with_snapshot;
use crate::services::discord::outbound::delivery_record::ExactJsonlSourceIdentity;
use crate::services::discord::turn_stop::{tmux_generation_file_mtime_ns, tmux_runtime_paths};
use crate::services::discord::{ChannelId, MessageId, SharedData};
use crate::services::session_host::TmuxSourceAuthority;
use captured_terminal_admission::{ParkedProof, captured_binding_matches};
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct TuiTerminalRange {
    pub identity: InflightTurnIdentity,
    pub result: String,
    pub rollout_path: String,
    pub session_id: String,
    pub source: ExactJsonlSourceIdentity,
    #[serde(default)]
    pub source_file_identity: Option<(u64, u64)>,
    /// How the admitted frame's provider record ended the turn; `Completed` is not written, so a
    /// completed range keeps its earlier bytes and older ranges read as `Completed`.
    #[serde(default, skip_serializing_if = "NativeTerminalKind::is_completed")]
    pub(in crate::services::discord) kind: NativeTerminalKind,
    // Only reconstruction from the durable captured Codex row grants this;
    // serialized frames and live admissions cannot widen cursor authority.
    #[serde(skip)]
    retained_codex_terminal: bool,
    #[serde(skip)]
    parked: Option<Box<ParkedProof>>,
}
pub type CodexRange = TuiTerminalRange;

#[derive(Debug)]
struct TerminalRowUnverified;

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}
fn canonical_regular_file(path: &str) -> Option<(PathBuf, u64)> {
    let path = std::fs::canonicalize(path).ok()?;
    let metadata = std::fs::metadata(&path).ok()?;
    metadata.is_file().then_some((path, metadata.len()))
}
fn marker_matches(tmux: &str, path: &Path, session: &str, start: u64) -> bool {
    crate::services::codex_tui::session::read_codex_tui_rollout_marker(tmux).is_some_and(|marker| {
        nonempty(marker.session_id.as_deref()) == Some(session)
            && marker.rollout_start_offset == Some(start)
            && std::fs::canonicalize(marker.rollout_path).ok().as_deref() == Some(path)
    })
}
fn binding_matches(tmux: &str, path: &Path, session: &str, offsets: [u64; 2]) -> bool {
    crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(tmux).is_some_and(
        |binding| {
            binding.runtime_kind == RuntimeHandoffKind::CodexTui
                && nonempty(binding.session_id.as_deref()) == Some(session)
                && offsets.contains(&binding.last_offset)
                && std::fs::canonicalize(binding.output_path).ok().as_deref() == Some(path)
        },
    )
}

impl InflightTurnState {
    pub fn requires_pinned_terminal_recovery(&self) -> bool {
        match (self.provider_kind(), self.runtime_kind) {
            (Some(ProviderKind::Claude), Some(RuntimeHandoffKind::ClaudeTui)) => {
                self.tui_terminal_source_file_identity.is_some()
                    || self.tui_terminal_generation_mtime_ns.is_some()
            }
            (Some(ProviderKind::Codex), Some(RuntimeHandoffKind::CodexTui)) => {
                self.tui_terminal_source_file_identity.is_some()
            }
            _ => false,
        }
    }

    #[allow(dead_code)]
    pub(in crate::services::discord) fn admit_codex_tui_terminal_frame(
        &mut self,
        persisted_baseline: &mut InflightTurnState,
        expected: &InflightTurnIdentity,
        can_deliver_directly: bool,
        message: StreamMessage,
    ) -> (StreamMessage, Option<CodexRange>, bool) {
        let StreamMessage::CodexTuiTerminalDone {
            error,
            result,
            session_id,
            rollout_path,
            tmux_session_name,
            turn_nonce,
            source_start,
            complete_record_end,
            captured_source: None,
            kind,
        } = message
        else {
            return (message, None, false);
        };
        let done = match &error {
            Some(error) => error.clone().into(),
            None => StreamMessage::Done {
                result: result.clone(),
                session_id: session_id.clone(),
            },
        };
        let Some(root) = inflight_runtime_root() else {
            return (done, None, true);
        };
        let admitted = admit_codex_terminal_range_in_root(
            &root,
            (self, persisted_baseline),
            expected,
            can_deliver_directly,
            (&result, session_id.as_deref(), &rollout_path, error),
            (&tmux_session_name, &turn_nonce),
            (source_start, complete_record_end),
        );
        (done, admitted.ok().map(|range| range.of_kind(kind)), true)
    }
}
fn admit_codex_terminal_range_in_root(
    root: &Path,
    states: (&mut InflightTurnState, &mut InflightTurnState),
    expected: &InflightTurnIdentity,
    can_deliver_directly: bool,
    frame: (&str, Option<&str>, &str, Option<CodexTurnError>),
    authority: (&str, &str),
    range: (u64, u64),
) -> Result<CodexRange, GuardedSaveOutcome> {
    let (local, baseline) = states;
    let (result, session, rollout, error) = frame;
    let (tmux, nonce) = authority;
    let (start, end) = range;
    let session = nonempty(session).ok_or(GuardedSaveOutcome::Unnameable)?;
    let tmux = nonempty(Some(tmux)).ok_or(GuardedSaveOutcome::Unnameable)?;
    let nonce = nonempty(Some(nonce)).ok_or(GuardedSaveOutcome::Unnameable)?;
    if !can_deliver_directly
        || local.provider_kind() != Some(ProviderKind::Codex)
        || local.runtime_kind != Some(RuntimeHandoffKind::CodexTui)
        || !StreamRelayAuthority::from_state(local).bridge_owns_relay()
        || local.response_sent_offset != 0
        || !captured_terminal_admission::body_admissible(result)
        || end <= start
    {
        return Err(GuardedSaveOutcome::AuthorityPinned);
    }
    let path = inflight_state_path(root, &ProviderKind::Codex, local.channel_id);
    let _lock = lock_inflight_state_path(&path).map_err(|_| GuardedSaveOutcome::IoError)?;
    let mut fresh = read_inflight_state_for_guarded_write(
        &path,
        &ProviderKind::Codex,
        local.channel_id,
        expected,
        "turn_bridge::codex_terminal_range",
    )?;
    if !expected.matches_state(&fresh)
        || fresh.runtime_kind != Some(RuntimeHandoffKind::CodexTui)
        || fresh.tmux_session_name.as_deref() != Some(tmux)
        || !captured_terminal_admission::nonce_matches(&fresh, nonce)
        || !captured_terminal_admission::range_matches(&fresh, start)
        || fresh.response_sent_offset != 0
        || fresh.restart_mode.is_some()
        || fresh.rebind_origin
        || fresh.terminal_delivery_committed
        || !StreamRelayAuthority::from_state(&fresh).bridge_owns_relay()
    {
        return Err(GuardedSaveOutcome::from_durable_authority(&fresh));
    }
    let (canonical, generation) =
        captured_terminal_admission::legacy_source(&fresh, rollout, tmux, session, (start, end))?;
    fresh.tui_terminal_error = error;
    persist_terminal_range(
        root,
        &path,
        (local, baseline),
        fresh,
        can_deliver_directly,
        (result, canonical, session),
        ((start, end), generation, None),
    )
}

fn persist_terminal_range(
    root: &Path,
    path: &Path,
    states: (&mut InflightTurnState, &mut InflightTurnState),
    mut fresh: InflightTurnState,
    can_deliver_directly: bool,
    frame: (&str, PathBuf, &str),
    source: ((u64, u64), i64, Option<(u64, u64)>),
) -> Result<TuiTerminalRange, GuardedSaveOutcome> {
    let (local, baseline) = states;
    let (result, canonical, session) = frame;
    let (range, generation, source_file_identity) = source;
    let canonical = canonical.display().to_string();
    #[cfg(any(test, feature = "test-support"))]
    let crash_after_admission = std::env::var("ADK_7453_CRASH_CHANNEL")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        == Some(fresh.channel_id);
    #[cfg(any(test, feature = "test-support"))]
    if crash_after_admission {
        assert_eq!(
            (local.full_response.len(), local.response_sent_offset),
            (13, 6),
            "unsaved local precondition"
        );
        assert_eq!(
            (fresh.full_response.len(), fresh.response_sent_offset),
            (6, 6),
            "durable precondition"
        );
    }
    let body_ownership = crate::services::discord::turn_bridge::stream_body_ownership_peek(
        ChannelId::new(fresh.channel_id),
        &fresh,
        can_deliver_directly,
    );
    #[cfg(any(test, feature = "test-support"))]
    crate::services::discord::turn_bridge::record_stream_test_event(
        fresh.channel_id,
        format!("admission-peek={body_ownership:?}"),
    );
    let preserve_progress = !matches!(body_ownership, Ok(false));
    if preserve_progress {
        if !InflightTurnIdentity::from_state(&fresh).matches_state(local)
            || fresh.turn_nonce != local.turn_nonce
            || fresh.runtime_kind != local.runtime_kind
            || (fresh.output_path != local.output_path
                && local
                    .output_path
                    .as_deref()
                    .and_then(|path| std::fs::canonicalize(path).ok())
                    .as_deref()
                    != Some(Path::new(&canonical)))
            || !fresh.same_coordinate_source(local)
            || !StreamRelayAuthority::from_state(local).bridge_owns_relay()
        {
            return Err(GuardedSaveOutcome::AuthorityPinned);
        }
        for state in [&fresh, &*local] {
            if state.response_sent_offset > state.full_response.len()
                || !state
                    .full_response
                    .is_char_boundary(state.response_sent_offset)
            {
                return Err(GuardedSaveOutcome::AuthorityPinned);
            }
        }
        // Preserve stream coordinates and unsaved local text with the source cursor atomically.
        let (body, frontier) = super::stamp_merge::merge_forward_response_progress(
            (&fresh.full_response, fresh.response_sent_offset),
            (&local.full_response, local.response_sent_offset),
        )
        .ok_or(GuardedSaveOutcome::AuthorityPinned)?;
        fresh.full_response = body;
        fresh.response_sent_offset = frontier;
    } else {
        fresh.full_response = result.to_string();
    }
    fresh.output_path = Some(canonical.clone());
    fresh.last_offset = range.1;
    fresh.tui_terminal_source_file_identity = source_file_identity;
    fresh.tui_terminal_generation_mtime_ns = Some(generation);
    let persisted = persist_under_lock_with_snapshot(
        root,
        path,
        &fresh,
        "inflight::runtime_stamp::admit_terminal_range",
    )
    .map_err(|_| GuardedSaveOutcome::IoError)?
    .ok_or(GuardedSaveOutcome::AuthorityPinned)?;
    baseline.clone_from(&persisted);
    if preserve_progress {
        local.full_response.clone_from(&persisted.full_response);
        local.response_sent_offset = persisted.response_sent_offset;
    }
    local.output_path.clone_from(&persisted.output_path);
    local.session_id.clone_from(&persisted.session_id);
    local.tui_terminal_source_file_identity = persisted.tui_terminal_source_file_identity;
    local.tui_terminal_generation_mtime_ns = persisted.tui_terminal_generation_mtime_ns;
    local
        .tui_terminal_error
        .clone_from(&persisted.tui_terminal_error);
    local.last_offset = persisted.last_offset;
    local.save_generation = persisted.save_generation;
    #[cfg(any(test, feature = "test-support"))]
    crate::services::discord::turn_bridge::record_stream_test_event(
        persisted.channel_id,
        format!(
            "admission-body={:?}/{}",
            persisted.full_response, persisted.response_sent_offset
        ),
    );
    #[cfg(any(test, feature = "test-support"))]
    if crash_after_admission {
        std::process::exit(73);
    }
    Ok(TuiTerminalRange {
        retained_codex_terminal: false,
        parked: None,
        kind: NativeTerminalKind::Completed,
        identity: InflightTurnIdentity::from_state(&persisted),
        result: result.to_string(),
        rollout_path: canonical,
        session_id: session.to_string(),
        source_file_identity,
        source: ExactJsonlSourceIdentity {
            provider: persisted.provider.clone(),
            tmux_session_name: persisted.tmux_session_name.clone().unwrap_or_default(),
            turn_nonce: persisted.turn_nonce.clone().unwrap_or_default(),
            range,
            generation_mtime_ns: generation,
            offset_authority_channel_id: persisted.delivery_record_owner_channel_id(),
            delivery_channel_id: persisted.channel_id,
        },
    })
}

impl TuiTerminalRange {
    pub(in crate::services::discord) async fn parked_current(&self, shared: &SharedData) -> bool {
        match &self.parked {
            Some(proof) => proof.matches(self) && proof.current_actor_matches(shared).await,
            None => true,
        }
    }
    pub(in crate::services::discord) fn new(
        identity: InflightTurnIdentity,
        result: String,
        rollout_path: String,
        session_id: String,
        source: ExactJsonlSourceIdentity,
        source_file_identity: Option<(u64, u64)>,
    ) -> Self {
        Self {
            identity,
            result,
            rollout_path,
            session_id,
            source,
            source_file_identity,
            retained_codex_terminal: false,
            parked: None,
            kind: NativeTerminalKind::Completed,
        }
    }

    fn of_kind(self, kind: NativeTerminalKind) -> Self {
        Self { kind, ..self }
    }

    /// Reconstruct only previously admitted evidence; live validation remains
    /// the existing publisher's responsibility.
    pub fn from_retained_tui_terminal(row: &InflightTurnState) -> Option<Self> {
        if !row.requires_pinned_terminal_recovery() {
            return None;
        }
        let captured = Self {
            retained_codex_terminal: row.provider_kind() == Some(ProviderKind::Codex),
            parked: None,
            // Pinned evidence was required above; an older pinned row reads as a completion.
            kind: row.tui_terminal_kind.unwrap_or_default(),
            identity: InflightTurnIdentity::from_state(row),
            result: row.full_response.clone(),
            rollout_path: row.output_path.clone()?,
            session_id: row.session_id.clone().unwrap_or_default(),
            source_file_identity: Some(row.tui_terminal_source_file_identity?),
            source: ExactJsonlSourceIdentity {
                provider: row.provider.clone(),
                tmux_session_name: row.tmux_session_name.clone()?,
                turn_nonce: row.turn_nonce.clone()?,
                range: (row.turn_start_offset?, row.last_offset),
                generation_mtime_ns: row.tui_terminal_generation_mtime_ns?,
                offset_authority_channel_id: row.delivery_record_owner_channel_id(),
                delivery_channel_id: row.channel_id,
            },
        };
        captured.source.is_authoritative().then_some(captured)
    }

    pub(in crate::services::discord) fn complete_record_end(&self) -> u64 {
        self.source.range.1
    }

    pub(in crate::services::discord) fn live_source_path(&self) -> Option<PathBuf> {
        self.source_path(false)
    }

    pub fn receipt_source_path(&self) -> Option<PathBuf> {
        self.source_path(true)
    }

    fn source_path(&self, receipt: bool) -> Option<PathBuf> {
        let source = &self.source;
        let (path, len) = canonical_regular_file(&self.rollout_path)?;
        let (start, end) = source.range;
        if self.source_file_identity.is_some() {
            return (start < end
                && len >= end
                && self
                    .source_file_identity
                    .is_some_and(|expected| file_identity(&path) == Some(expected)))
            .then_some(path);
        }
        let marker = crate::services::codex_tui::session::read_codex_tui_rollout_marker(
            &source.tmux_session_name,
        )?;
        let marker_offset = marker.rollout_start_offset?;
        (len >= end
            && nonempty(marker.session_id.as_deref()) == Some(self.session_id.as_str())
            && std::fs::canonicalize(marker.rollout_path).ok().as_deref() == Some(&path)
            && (marker_offset == start
                || (receipt && marker_offset > start && marker_offset <= len)))
            .then_some(path)
    }

    pub(in crate::services::discord) fn source_authority_is_live(
        &self,
        authority: &TmuxSourceAuthority<'_>,
    ) -> bool {
        self.source_binding_matches(authority, false)
    }
    /// Cursor progress preserves an old exact receipt; new publication still
    /// requires the captured end to be the current binding cursor.
    pub(in crate::services::discord) fn source_receipt_is_live(
        &self,
        authority: &TmuxSourceAuthority<'_>,
    ) -> bool {
        self.source_binding_matches(authority, true)
    }
    fn source_binding_matches(&self, authority: &TmuxSourceAuthority<'_>, receipt: bool) -> bool {
        // The caller holds `authority` through Current advance + receipt, so
        // this marker/generation/binding tuple cannot change after the check.
        let source = &self.source;
        let tmux = &source.tmux_session_name;
        let Some(path) = self.source_path(receipt) else {
            return false;
        };
        if self.source_file_identity.is_some() {
            return tmux_generation_file_mtime_ns(tmux) == source.generation_mtime_ns
                && crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)
                    .is_some_and(|binding| captured_binding_matches(&binding, &path, &self.session_id, source.range, receipt || self.retained_codex_terminal, if source.provider == ProviderKind::Codex.as_str() { RuntimeHandoffKind::CodexTui } else { RuntimeHandoffKind::ClaudeTui }, self.parked.as_deref().filter(|proof| proof.matches(self))));
        }
        tmux_generation_file_mtime_ns(tmux) == source.generation_mtime_ns
            && crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session_under_source_authority(authority).is_some_and(|binding| {
                binding.runtime_kind == RuntimeHandoffKind::CodexTui
                    && canonical_regular_file(&binding.output_path).is_some_and(|(bound, _)| bound == path)
                    && nonempty(binding.session_id.as_deref()) == Some(self.session_id.as_str())
                    && (!receipt || crate::services::codex_tui::session::read_codex_tui_rollout_marker(tmux)
                        .and_then(|marker| marker.rollout_start_offset).is_some_and(|offset| offset <= binding.last_offset))
                    && (binding.last_offset == source.range.1
                        || (receipt && binding.last_offset > source.range.1))
            })
    }
    fn with_revalidated_row<T>(
        &self,
        local: &InflightTurnState,
        validate: impl FnOnce(&InflightTurnState) -> T,
    ) -> Result<T, TerminalRowUnverified> {
        let source = &self.source;
        let (start, _) = source.range;
        if source.delivery_channel_id != local.channel_id
            || !self.identity.matches_state(local)
            || !StreamRelayAuthority::from_state(local).bridge_owns_relay()
            || local.restart_mode.is_some()
            || local.rebind_origin
            || local.terminal_delivery_committed
        {
            return Err(TerminalRowUnverified);
        }
        let root = inflight_runtime_root().ok_or(TerminalRowUnverified)?;
        let provider = ProviderKind::from_str_or_unsupported(&source.provider);
        let runtime = if provider == ProviderKind::Claude {
            RuntimeHandoffKind::ClaudeTui
        } else if provider == ProviderKind::Codex {
            RuntimeHandoffKind::CodexTui
        } else {
            return Err(TerminalRowUnverified);
        };
        let path = inflight_state_path(&root, &provider, local.channel_id);
        let _lock = lock_inflight_state_path(&path).map_err(|_| TerminalRowUnverified)?;
        let fresh = read_inflight_state_for_guarded_write(
            &path,
            &provider,
            local.channel_id,
            &self.identity,
            "terminal_delivery::codex_terminal_range",
        )
        .map_err(|_| TerminalRowUnverified)?;
        if !self.identity.matches_state(&fresh)
            || fresh.provider_kind() != Some(provider.clone())
            || fresh.runtime_kind != Some(runtime)
            || fresh.tmux_session_name.as_deref() != Some(source.tmux_session_name.as_str())
            || nonempty(fresh.turn_nonce.as_deref()) != Some(source.turn_nonce.as_str())
            || fresh.turn_start_offset != Some(start)
            || fresh.delivery_record_owner_channel_id() != source.offset_authority_channel_id
            || fresh.restart_mode.is_some()
            || fresh.rebind_origin
            || fresh.terminal_delivery_committed
            || !StreamRelayAuthority::from_state(&fresh).bridge_owns_relay()
            || tmux_generation_file_mtime_ns(&source.tmux_session_name)
                != source.generation_mtime_ns
        {
            return Err(TerminalRowUnverified);
        }
        Ok(validate(&fresh))
    }

    fn matches_durable_terminal(&self, fresh: &InflightTurnState, path: &Path) -> bool {
        fresh.output_path.as_deref() == Some(path.to_string_lossy().as_ref())
            && fresh.last_offset == self.source.range.1
            && fresh.full_response == self.result
            && (self.source_file_identity.is_none()
                || (fresh.tui_terminal_source_file_identity == self.source_file_identity
                    && fresh.tui_terminal_generation_mtime_ns
                        == Some(self.source.generation_mtime_ns)))
    }

    pub fn revalidated_source(
        &self,
        local: &InflightTurnState,
    ) -> Result<Option<CodexRange>, impl std::fmt::Debug + use<>> {
        self.with_revalidated_row(local, |fresh| {
            let source = &self.source;
            let (start, end) = source.range;
            let canonical = self.live_source_path()?;
            let exact = self.matches_durable_terminal(fresh, &canonical)
                && if self.source_file_identity.is_some() {
                    crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(
                        &source.tmux_session_name,
                    )
                    .is_some_and(|binding| {
                        captured_binding_matches(
                            &binding,
                            &canonical,
                            &self.session_id,
                            (start, end),
                            self.retained_codex_terminal,
                            fresh.runtime_kind.unwrap(),
                            self.parked.as_deref().filter(|proof| proof.matches(self)),
                        )
                    })
                } else {
                    binding_matches(
                        &source.tmux_session_name,
                        &canonical,
                        &self.session_id,
                        [end; 2],
                    )
                };
            exact.then(|| self.clone())
        })
    }
}

pub fn stamp_runtime_handoff_if_matches_identity<T: GuardedStampTarget>(
    state: T,
    expected: &InflightTurnIdentity,
    caller: &'static str,
) -> GuardedSaveOutcome {
    let Some(root) = inflight_runtime_root() else {
        return GuardedSaveOutcome::IoError;
    };
    stamp_runtime_handoff_if_matches_identity_in_root(&root, state, expected, caller)
}

pub(in crate::services::discord::inflight) fn stamp_runtime_handoff_if_matches_identity_in_root<
    T: GuardedStampTarget,
>(
    root: &Path,
    state: T,
    expected: &InflightTurnIdentity,
    caller: &'static str,
) -> GuardedSaveOutcome {
    let requested = state.local_state();
    let baseline = state.baseline_state();
    let Some(provider) = requested.provider_kind() else {
        return GuardedSaveOutcome::IoError;
    };
    let captured_nonce = requested.turn_nonce.as_deref();
    if baseline.is_some_and(|row| !row.owned_by_turn_nonce(captured_nonce)) {
        return GuardedSaveOutcome::SuccessorOwned;
    }
    let path = inflight_state_path(root, &provider, requested.channel_id);
    let Ok(_lock) = lock_inflight_state_path(&path) else {
        return GuardedSaveOutcome::IoError;
    };
    let mut on_disk = match read_owned_row_for_guarded_write(
        &path,
        &provider,
        requested.channel_id,
        expected,
        captured_nonce,
        caller,
    ) {
        Ok(on_disk) => on_disk,
        Err(outcome) => return outcome,
    };
    if let Some(refusal) =
        stamp_guard::stamp_identity_refusal(&provider, requested, expected, &on_disk, caller)
    {
        return refusal;
    }

    let mut candidate = std::borrow::Cow::Borrowed(requested);
    if let Some(base) = baseline
        && on_disk.tmux_execution_nonce.is_some()
        && host_locator::runtime_binding_admitted(base, &on_disk)
        && [base, requested].into_iter().all(|row| {
            host_locator::hosted_binding(row) == (None, None, None, None)
                && row.tmux_session_name == on_disk.tmux_session_name
                && InflightEpisodePin::from_state(row)
                    .is_same_episode_as(&InflightEpisodePin::from_state(&on_disk))
        })
    {
        let row = candidate.to_mut();
        row.tmux_execution_nonce = on_disk.tmux_execution_nonce.clone();
        if row.session_id.is_none() {
            row.session_id.clone_from(&on_disk.session_id);
        }
        if row.output_path.is_none() {
            row.output_path.clone_from(&on_disk.output_path);
        }
        row.runtime_kind = row.runtime_kind.or(on_disk.runtime_kind);
    }
    if !host_locator::runtime_binding_admitted(&on_disk, &candidate) {
        return GuardedSaveOutcome::AuthorityPinned;
    }
    if !merge_runtime_stamp_progress(&mut on_disk, &candidate) {
        tracing::warn!(
            provider = %provider.as_str(),
            channel_id = requested.channel_id,
            caller,
            "runtime-handoff stamp rejected because local and durable responses diverged"
        );
        return GuardedSaveOutcome::AuthorityPinned;
    }

    let unbound = on_disk.tmux_execution_nonce.is_none();
    macro_rules! merge_group {
        ($($field:ident),+ $(,)?) => {{
            let same = |a: &InflightTurnState, b: &InflightTurnState| {
                $(a.$field == b.$field)&&+
            };
            if baseline.is_none_or(|base| !same(base, requested)) {
                if baseline.is_some_and(|base| !same(base, &on_disk)) && !same(&candidate, &on_disk) {
                    return GuardedSaveOutcome::AuthorityPinned;
                }
                $(on_disk.$field.clone_from(&candidate.$field);)+
            }
        }};
    }
    merge_group!(
        runtime_kind,
        tmux_session_name,
        output_path,
        input_fifo_path,
        session_id,
        hosted_record_id,
        hosted_execution_nonce,
        host_locator,
        tmux_execution_nonce,
    );
    merge_group!(
        watcher_owner_channel_id,
        watcher_owns_live_relay,
        relay_owner_kind
    );
    let persist = || {
        persist_under_lock_with_snapshot(
            root,
            &path,
            &on_disk,
            "src/services/discord/inflight.rs:stamp_runtime_handoff_if_matches_identity_in_root",
        )
    };
    let result = match (
        unbound,
        on_disk.tmux_execution_nonce.as_deref(),
        on_disk.tmux_session_name.as_deref(),
    ) {
        (true, Some(nonce), Some(owner)) => {
            use crate::services::tui_prompt_dedupe::binding_context::{
                SpawnNonceMarker, observe_spawn_nonce_marker,
            };
            crate::services::session_host::with_tmux_source_authority(owner, |_| {
                match observe_spawn_nonce_marker(owner) {
                    SpawnNonceMarker::Known(current) if current == nonce => persist(),
                    _ => Ok(None),
                }
            })
        }
        _ => persist(),
    };
    match result {
        Ok(Some(persisted)) => {
            state.adopt_persisted(persisted);
            GuardedSaveOutcome::Saved
        }
        Ok(None) => GuardedSaveOutcome::AuthorityPinned,
        Err(error) => {
            tracing::warn!(
                provider = %provider.as_str(),
                channel_id = requested.channel_id,
                caller,
                error = %error,
                "runtime-handoff stamp failed; leaving durable row untouched"
            );
            GuardedSaveOutcome::IoError
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::codex_tui::session::write_codex_tui_rollout_marker_with_start_offset as write_marker;
    use crate::services::{session_host::session_temp_path, tui_prompt_dedupe as dedupe};
    fn runtime_seed(
        provider: ProviderKind,
        channel_id: u64,
        tmux_session_name: Option<&str>,
    ) -> InflightTurnState {
        InflightTurnState::new(
            provider,
            channel_id,
            Some("adk-4259-r2".to_string()),
            42_001,
            77_010,
            18,
            "runtime handoff".to_string(),
            Some("provider-session-before-handoff".to_string()),
            tmux_session_name.map(str::to_string),
            Some("/seeded/runtime-output.jsonl".to_string()),
            None,
            512,
        )
    }

    fn load(root: &Path, provider: &ProviderKind, channel_id: u64) -> InflightTurnState {
        let path = inflight_state_path(root, provider, channel_id);
        serde_json::from_str(&std::fs::read_to_string(path).expect("read inflight row"))
            .expect("parse inflight row")
    }

    #[cfg(unix)]
    #[test]
    fn codex_terminal_range_cold_admission_and_exit_owner_5264() {
        if !crate::services::tui_o::cutover::test_override::in_empty_list_process(concat!(
            module_path!(),
            "::codex_terminal_range_cold_admission_and_exit_owner_5264"
        )) {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        let root = inflight_runtime_root().unwrap();
        let _dedupe = dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for (index, start, binding_at_end, pathless_cold) in [
            (0, 0, false, true),
            (1, 0, false, false),
            (2, 3, false, false),
            (3, 3, true, false),
        ] {
            dedupe::reset_state_for_tests();
            let tmux = format!("AgentDesk-codex-range-5264-{index}");
            let rollout = temp.path().join(format!("rollout-{index}.jsonl"));
            std::fs::write(&rollout, b"{}\n{}\n{}\n").unwrap();
            let end = start + 3;
            write_marker(&tmux, &rollout, Some("raw-session"), Some(start)).unwrap();
            std::fs::write(session_temp_path(&tmux, "generation"), b"1").unwrap();
            let mut local = runtime_seed(ProviderKind::Codex, 52_640_001 + index, Some(&tmux));
            local.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
            local.turn_nonce = Some("turn-nonce".into());
            (local.turn_start_offset, local.last_offset) = (Some(start), start);
            local.output_path = (!pathless_cold).then(|| tmux_runtime_paths(&tmux).0);
            let mut binding = dedupe::TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::CodexTui,
                output_path: rollout.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some("raw-session".into()),
                last_offset: if binding_at_end { end } else { start },
                relay_last_offset: None,
            };
            if start > 0 {
                dedupe::register_tmux_runtime_binding(&tmux, binding.clone());
                local.output_path = Some(binding.output_path.clone());
            } else if pathless_cold {
                assert_eq!(
                    local.output_path, None,
                    "cold dead-session seed is pathless"
                );
            } else {
                assert_eq!(
                    local.output_path.as_deref(),
                    Some(tmux_runtime_paths(&tmux).0.as_str()),
                    "cold live-session seed retains the legacy wrapper path",
                );
            }
            save_inflight_state_in_root(&root, &local).unwrap();
            let expected = InflightTurnIdentity::from_state(&local);
            let mut baseline = local.clone();
            let frame = |nonce: &str| StreamMessage::CodexTuiTerminalDone {
                error: None,
                captured_source: None,
                result: "answer".into(),
                session_id: Some("raw-session".into()),
                rollout_path: rollout.display().to_string(),
                tmux_session_name: tmux.clone(),
                turn_nonce: nonce.into(),
                source_start: start,
                complete_record_end: end,
                kind: NativeTerminalKind::Completed,
            };
            let rejected = local.admit_codex_tui_terminal_frame(
                &mut baseline,
                &expected,
                true,
                frame("wrong"),
            );
            assert!(rejected.1.is_none());
            let latch = local
                .admit_codex_tui_terminal_frame(&mut baseline, &expected, true, frame("turn-nonce"))
                .1
                .unwrap();
            let mut persisted = load(&root, &ProviderKind::Codex, local.channel_id);
            assert_eq!(persisted.full_response, "answer");
            assert_eq!(persisted.last_offset, end);
            assert_eq!(persisted.response_sent_offset, 0);
            binding.last_offset = end;
            dedupe::register_tmux_runtime_binding(&tmux, binding);
            let source = latch.revalidated_source(&local).unwrap().unwrap();
            assert_eq!(source.source.range, (start, end));
            assert_eq!(source.source.turn_nonce, "turn-nonce");
            assert_eq!(source.source.offset_authority_channel_id, local.channel_id);
            assert_eq!(source.source.delivery_channel_id, local.channel_id);
            persisted.set_relay_owner_kind(RelayOwnerKind::Watcher);
            save_inflight_state_in_root(&root, &persisted).unwrap();
            assert!(latch.revalidated_source(&local).is_err());
        }
    }

    #[test]
    fn claude_tui_runtime_stamp_accepts_none_to_projects_output_path() {
        let root = tempfile::tempdir().expect("runtime root");
        let provider = ProviderKind::Claude;
        let channel_id = 42_592_150;
        let mut seed = runtime_seed(provider.clone(), channel_id, Some("AgentDesk-claude-4997"));
        seed.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
        seed.output_path = None;
        seed.input_fifo_path = Some("/runtime/claude-4997.input".to_string());
        save_inflight_state_in_root(root.path(), &seed).expect("seed ClaudeTui row");
        let expected = InflightTurnIdentity::from_state(&seed);

        let mut handoff = seed.clone();
        handoff.output_path = Some("/projects/claude-4997.jsonl".to_string());
        assert_eq!(
            stamp_runtime_handoff_if_matches_identity_in_root(
                root.path(),
                &handoff,
                &expected,
                "test::claude_tui_none_to_projects_output",
            ),
            GuardedSaveOutcome::Saved,
        );
        let persisted = load(root.path(), &provider, channel_id);
        assert_eq!(
            (
                persisted.output_path.as_deref(),
                persisted.request_owner_user_id
            ),
            (Some("/projects/claude-4997.jsonl"), 42_001)
        );
        assert_eq!(persisted.input_fifo_path, seed.input_fifo_path);
    }

    #[cfg(unix)]
    #[test]
    fn prelaunch_handoff_preserves_tmux_pin_progress_and_concurrent_owner() {
        let _guard = crate::config::TestRuntimeRootGuard::new();
        let root = inflight_runtime_root().unwrap();
        let provider = ProviderKind::Claude;
        let channel = 42_592_551;
        let pane = format!("prelaunch-{}", uuid::Uuid::new_v4());
        let mut seed = runtime_seed(provider.clone(), channel, Some(&pane));
        seed.turn_nonce = Some("prelaunch-turn".into());
        seed.born_generation = 1;
        seed.runtime_kind = None;
        seed.session_id = None;
        seed.output_path = None;
        seed.input_fifo_path = Some("/runtime/prelaunch.input".into());
        seed.last_offset = 0;
        save_inflight_state_in_root(&root, &seed).unwrap();
        let base = load(&root, &provider, channel);
        let expected = InflightTurnIdentity::from_state(&base);
        let stamp = |row: &mut InflightTurnState| {
            stamp_runtime_handoff_if_matches_identity_in_root(
                &root,
                (&base, row),
                &expected,
                "test::prelaunch",
            )
        };
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let marker = PathBuf::from(session_temp_path(&pane, "spawn_nonce"));
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(marker, &nonce).unwrap();
        let mut pin = base.clone();
        pin.tmux_execution_nonce = Some(nonce.clone());
        pin.session_id = Some("pinned-session".into());
        pin.output_path = Some("/projects/pinned.jsonl".into());
        pin.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
        pin.input_fifo_path = None;
        pin.last_offset = 990;
        assert_eq!(stamp(&mut pin), GuardedSaveOutcome::Saved);
        let mut owner = base.clone();
        owner.watcher_owner_channel_id = Some(channel + 1);
        owner.set_relay_owner_kind(RelayOwnerKind::Watcher);
        assert_eq!(stamp(&mut owner), GuardedSaveOutcome::Saved);
        assert_eq!(owner.last_offset, 990);
        assert_eq!(owner.session_id, pin.session_id);
        assert_eq!(owner.tmux_execution_nonce, pin.tmux_execution_nonce);
        let mut ready = base.clone();
        ready.runtime_kind = pin.runtime_kind;
        ready.output_path.clone_from(&pin.output_path);
        ready.input_fifo_path = None;
        ready.last_offset = 512;
        for field in ["session", "path", "pane", "nonce", "host", "owner"] {
            let mut wrong = ready.clone();
            match field {
                "session" => wrong.session_id = Some("other".into()),
                "path" => wrong.output_path = Some("/projects/other.jsonl".into()),
                "pane" => wrong.tmux_session_name = Some("other-pane".into()),
                "nonce" => wrong.tmux_execution_nonce = Some("different".into()),
                "host" => wrong.hosted_execution_nonce = Some(nonce.clone()),
                _ => wrong.watcher_owner_channel_id = Some(channel + 2),
            }
            assert_eq!(
                stamp(&mut wrong),
                GuardedSaveOutcome::AuthorityPinned,
                "{field}"
            );
        }
        assert_eq!(stamp(&mut ready), GuardedSaveOutcome::Saved);
        let saved = load(&root, &provider, channel);
        assert_eq!(saved.last_offset, 990);
        assert_eq!(saved.watcher_owner_channel_id, Some(channel + 1));
        assert_eq!(saved.tmux_execution_nonce.as_deref(), Some(nonce.as_str()));
        assert_eq!(saved.session_id, pin.session_id);
        assert_eq!(ready.save_generation, saved.save_generation);
        assert_eq!(ready.tmux_execution_nonce, saved.tmux_execution_nonce);
        assert_eq!(ready.session_id, saved.session_id);
        assert_eq!(
            save_inflight_state_if_identity_unchanged_in_root(
                &root,
                &mut ready,
                "test::after_ready"
            ),
            GuardedSaveOutcome::Saved
        );
        ready.set_restart_mode(crate::domain::lifecycle::InflightRestartMode::DrainRestart);
        save_inflight_state_in_root(&root, &ready).unwrap();
        assert_ne!(stamp(&mut base.clone()), GuardedSaveOutcome::Saved);
    }

    #[test]
    fn runtime_stamp_preserves_concurrent_progress_and_adopts_exact_persisted_row() {
        let root = tempfile::tempdir().expect("runtime root");
        let provider = ProviderKind::Codex;
        let channel_id = 42_592_550;
        let seed = runtime_seed(provider.clone(), channel_id, None);
        save_inflight_state_in_root(root.path(), &seed).expect("seed owner row");
        let baseline = load(root.path(), &provider, channel_id);
        let expected = InflightTurnIdentity::from_state(&baseline);

        let mut durable_progress = baseline.clone();
        durable_progress.current_msg_id = 800_001;
        durable_progress.current_msg_len = 37;
        durable_progress.full_response = "watcher response".to_string();
        durable_progress.response_sent_offset = durable_progress.full_response.len();
        durable_progress.current_tool_line = Some("watcher tool".to_string());
        durable_progress.any_tool_used = true;
        durable_progress.watcher_owner_channel_id = Some(channel_id + 1);
        durable_progress.set_relay_owner_kind(RelayOwnerKind::Watcher);
        save_inflight_state_in_root(root.path(), &durable_progress)
            .expect("advance same-turn durable progress");
        let durable_progress = load(root.path(), &provider, channel_id);

        let mut local = baseline.clone();
        local.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
        local.tmux_session_name = Some("AgentDesk-codex-r7-exact".to_string());
        local.output_path = Some("/runtime/r7-exact.jsonl".to_string());
        local.last_offset = 4_096;
        assert_eq!(
            stamp_runtime_handoff_if_matches_identity_in_root(
                root.path(),
                (&baseline, &mut local),
                &expected,
                "test::runtime_exact_adoption",
            ),
            GuardedSaveOutcome::Saved,
        );

        let persisted = load(root.path(), &provider, channel_id);
        assert_eq!(
            serde_json::to_value(&local).expect("serialize adopted local row"),
            serde_json::to_value(&persisted).expect("serialize persisted row"),
        );
        assert!(persisted.save_generation > durable_progress.save_generation);
        assert_eq!(persisted.current_msg_id, 800_001);
        assert_eq!(persisted.full_response, "watcher response");
        assert_eq!(persisted.current_tool_line.as_deref(), Some("watcher tool"));
        assert_eq!(persisted.watcher_owner_channel_id, Some(channel_id + 1));
        assert_eq!(
            persisted.effective_relay_owner_kind(),
            RelayOwnerKind::Watcher
        );
        assert_eq!(persisted.runtime_kind, Some(RuntimeHandoffKind::CodexTui));
        assert_eq!(
            persisted.tmux_session_name.as_deref(),
            Some("AgentDesk-codex-r7-exact")
        );
        assert_eq!(persisted.last_offset, 4_096);
    }
}

fn file_identity(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path).ok()?;
        metadata
            .is_file()
            .then_some((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

impl InflightTurnState {
    /// Captured native completions require the reader's file, generation and
    /// original actor. Invalid evidence never degrades to an unpinned Done;
    /// Codex callers without a captured source retain their established gate.
    pub async fn admit_tui_terminal_frame(
        &mut self,
        baseline: &mut InflightTurnState,
        expected: &InflightTurnIdentity,
        can_deliver_directly: bool,
        actor_authority: (
            &SharedData,
            &std::sync::Arc<crate::services::provider::CancelToken>,
        ),
        observed_response: &str,
        message: StreamMessage,
    ) -> Result<
        (
            StreamMessage,
            Option<TuiTerminalRange>,
            bool,
            Option<NativeTerminalKind>,
        ),
        GuardedSaveOutcome,
    > {
        let provider = if matches!(
            &message,
            StreamMessage::CodexTuiTerminalDone {
                captured_source: Some(_),
                ..
            }
        ) {
            ProviderKind::Codex
        } else {
            ProviderKind::Claude
        };
        let runtime = if provider == ProviderKind::Codex {
            RuntimeHandoffKind::CodexTui
        } else {
            RuntimeHandoffKind::ClaudeTui
        };
        let (StreamMessage::ClaudeTuiTerminalDone {
            result,
            session_id,
            transcript_path,
            tmux_session_name,
            turn_nonce,
            source_start,
            complete_record_end,
            generation_mtime_ns,
            source_file_dev,
            source_file_ino,
            actor,
            kind,
        }
        | StreamMessage::CodexTuiTerminalDone {
            error: _,
            result,
            session_id,
            rollout_path: transcript_path,
            tmux_session_name,
            turn_nonce,
            source_start,
            complete_record_end,
            captured_source:
                Some(crate::services::agent_protocol::CapturedTuiTerminalSource {
                    generation_mtime_ns,
                    source_file_dev,
                    source_file_ino,
                    actor,
                }),
            kind,
        }) = message
        else {
            let admitted = captured_terminal_admission::admit_uncaptured_terminal(
                self,
                baseline,
                expected,
                can_deliver_directly,
                message,
            );
            return admitted
                .await
                .map(|(msg, range, terminal)| (msg, range, terminal, None));
        };
        let (shared, bridge_actor) = actor_authority;
        let result = if result.trim().is_empty() {
            observed_response.to_owned()
        } else {
            result
        };
        let mismatch = GuardedSaveOutcome::SuccessorOwned;
        let captured = actor.upgrade().ok_or(mismatch)?;
        if !std::sync::Arc::ptr_eq(&captured, bridge_actor)
            || bridge_actor.turn_nonce() != Some(turn_nonce.as_str())
        {
            return Err(mismatch);
        }
        let mailbox = shared
            .mailbox_peek(serenity::all::ChannelId::new(self.channel_id))
            .ok_or(mismatch)?;
        if !mailbox
            .snapshot()
            .await
            .cancel_token
            .as_ref()
            .is_some_and(|current| std::sync::Arc::ptr_eq(current, &captured))
        {
            return Err(mismatch);
        }
        if generation_mtime_ns == 0
            && crate::services::provider::herdr_provider_terminal_only(Some(bridge_actor)).is_some()
        {
            let frame = herdr_terminal_admission::HerdrFrame {
                provider,
                result,
                session_id,
                path: transcript_path,
                logical: tmux_session_name,
                turn_nonce,
                source_start,
                end: complete_record_end,
                file: (source_file_dev, source_file_ino),
                kind,
            };
            return self
                .admit_herdr_terminal(baseline, expected, can_deliver_directly, captured, frame)
                .await;
        }
        #[cfg(any(test, feature = "test-support"))]
        let hook = crate::services::discord::turn_bridge::TERMINAL_PREPARE_TEST_HOOK
            .lock()
            .unwrap()
            .clone();
        #[cfg(any(test, feature = "test-support"))]
        if let Some(hook) = hook
            && hook.channel_id == self.channel_id
            && hook.before_admission
        {
            hook.entered.notify_one();
            hook.release.notified().await;
        }
        let admission = captured_terminal_admission::CapturedTerminalAdmission {
            provider,
            runtime,
            result,
            session_id,
            transcript_path,
            tmux_session_name,
            turn_nonce,
            source_start,
            complete_record_end,
            generation_mtime_ns,
            source_file_dev,
            source_file_ino,
            captured,
            can_deliver_directly,
            kind,
        };
        let mut local = self.clone();
        let mut persisted = baseline.clone();
        let expected = expected.clone();
        // Keep the complete lock-held transaction off the scheduler, including release.
        let (outcome, local, persisted) = tokio::task::spawn_blocking(move || {
            let outcome = admission.admit(&mut local, &mut persisted, &expected);
            (outcome, local, persisted)
        })
        .await
        .map_err(|_| GuardedSaveOutcome::IoError)?;
        *self = local;
        *baseline = persisted;
        outcome.map(|(msg, range, terminal)| (msg, range, terminal, None))
    }

    /// A Herdr typed terminal: admitted, it becomes the turn's Done carrying its kind; refused, it
    /// stays an error, so no Herdr terminal degrades to a terminal-capable plain Done.
    async fn admit_herdr_terminal(
        &mut self,
        baseline: &mut InflightTurnState,
        expected: &InflightTurnIdentity,
        can_deliver_directly: bool,
        actor: std::sync::Arc<crate::services::provider::CancelToken>,
        frame: herdr_terminal_admission::HerdrFrame,
    ) -> Result<
        (
            StreamMessage,
            Option<TuiTerminalRange>,
            bool,
            Option<NativeTerminalKind>,
        ),
        GuardedSaveOutcome,
    > {
        let (mut local, mut persisted, expected) =
            (self.clone(), baseline.clone(), expected.clone());
        let done = StreamMessage::Done {
            result: frame.result.clone(),
            session_id: frame.session_id.clone(),
        };
        #[cfg(any(test, feature = "test-support"))]
        let binding_root = crate::services::tui_prompt_dedupe::binding_events::test_root();
        // The marker, binding log and transcript reads and the lock-held commit stay off the scheduler.
        let (admitted, local, persisted) = tokio::task::spawn_blocking(move || {
            #[cfg(any(test, feature = "test-support"))]
            crate::services::tui_prompt_dedupe::binding_events::set_test_root(
                binding_root.as_deref(),
            );
            let states = (&mut local, &mut persisted);
            let admitted = frame.admit(states, &expected, can_deliver_directly, &actor);
            (admitted, local, persisted)
        })
        .await
        .map_err(|_| GuardedSaveOutcome::IoError)?;
        *self = local;
        *baseline = persisted;
        admitted.map(|kind| {
            let message = self
                .tui_terminal_error
                .clone()
                .map_or(done, StreamMessage::from);
            (message, None, true, Some(kind))
        })
    }
}

#[cfg(all(test, unix))]
#[path = "runtime_stamp/claude_terminal_tests.rs"]
mod claude_terminal_tests;

#[cfg(all(unix, any(test, feature = "test-support")))]
#[path = "runtime_stamp/claude_terminal_fixture_test_support.rs"]
pub mod claude_terminal_fixture_tests;

#[path = "runtime_stamp/stamp_guard.rs"]
mod stamp_guard;

#[path = "runtime_stamp/captured_terminal_admission.rs"]
mod captured_terminal_admission;

#[path = "runtime_stamp/herdr_terminal_admission.rs"]
pub mod herdr_terminal_admission;

#[path = "runtime_stamp/before_start_stop_admission.rs"]
pub(in crate::services::discord::inflight) mod before_start_stop_admission;
