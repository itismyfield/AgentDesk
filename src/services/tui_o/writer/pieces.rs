//! What the writer owes for each spooled record: the A0 identity, seal and split rules, with the
//! split text kept so it can be posted.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use super::input_notices::{NoticeOrigin, needs_origin};
use super::reply_anchor::{Coord, ReplyRef};
pub use super::tool_cards::ToolCardInputs;
use super::tool_cards::{ToolCardRun, ToolMeta};
use super::tool_images::{self, ImageBody};
pub use super::turn_summary::SummaryInputs;
use super::turn_summary::TurnSummaryRun;
use crate::services::tui_o::shadow::identity::{
    RecordFact, RefusalPrompts, UnitContent, classify_with_version, codex_announced_body,
};
use crate::services::tui_o::shadow::seal::{AnnouncedBody, SealOutcome, SealRegistry};
use crate::services::tui_o::shadow::unit_plan::{UnitPlan, plan_with_version, split_payload};
use crate::services::tui_o::shadow::{
    CapturedRecord, IDENTITY_VERSION, SAFETY_REFUSAL_IDENTITY_VERSION, ShadowProvider, SourceId,
    THINKING_LABEL_VERSION, UnitKey, UnitKind,
};
use crate::services::tui_o::store::ledger::SettledCoord;
use crate::services::tui_turn_state::TuiTurnState;
use crate::utils::format::is_no_reply_only;

pub use crate::services::tui_o::store::ledger::exclusion_reason::{
    TOOL_CALL_CARD, TOOL_CALL_PANEL, TOOL_RESULT_INTERNAL,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PieceWork {
    pub tool_card_members: Vec<String>,
    pub unit_key: UnitKey,
    pub index: u32,
    pub payload: String,
    pub output_origin:
        Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    pub notice_origin: Option<Box<super::input_notices::NoticeOrigin>>,
    pub reply: Option<super::reply_anchor::ReplyRef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageAttachment {
    pub(super) sha256: String,
    pub(super) bytes: Vec<u8>,
    pub(super) filename: String,
    pub(super) already_uploaded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Derived {
    Piece(PieceWork),
    Image(PieceWork, Arc<ImageAttachment>),
    SkipResumeChrome {
        at: u64,
    },
    Excluded {
        unit_key: UnitKey,
        reason: String,
    },
    /// A record the identity rules cannot place; the channel stops rather than skip it.
    Blocked {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwedWork {
    pub derived: Derived,
    /// The stored source and native record range the work came from; a coordinate, not a permit.
    pub source: crate::services::tui_o::shadow::SourceId,
    pub range: std::ops::Range<u64>,
    pub origin:
        Option<crate::services::tui_prompt_dedupe::codex_verified::provenance::dormant::OwedOrigin>,
}

type OwedCoordKey = (UnitKey, Option<u32>);

pub(super) fn owed_coord_key(item: &Derived) -> Option<(&UnitKey, Option<u32>)> {
    match item {
        Derived::Piece(piece) | Derived::Image(piece, _) => {
            Some((&piece.unit_key, Some(piece.index)))
        }
        Derived::Excluded { unit_key, .. } => Some((unit_key, None)),
        Derived::Blocked { .. } | Derived::SkipResumeChrome { .. } => None,
    }
}

#[derive(Default)]
struct UserUploads {
    turn: Option<String>,
    hashes: HashSet<String>,
    calls: HashSet<String>,
}

#[derive(Clone, Copy)]
enum UnitProjection {
    Record(u32),
    PhysicalEnd(u32),
}

#[cfg(unix)]
#[derive(Default)]
struct LiveSafety {
    through: HashMap<SourceId, u64>,
    events: Vec<super::actor::native_input::SafetyObservation>,
}

#[cfg(unix)]
impl LiveSafety {
    fn floor(&mut self, source: &SourceId) -> &mut u64 {
        self.through
            .entry(SourceId {
                dev: 0,
                ..source.clone()
            })
            .or_default()
    }
}

pub struct UnitDeriver {
    channel: u64,
    provider: ShadowProvider,
    seals: SealRegistry,
    pub(super) cards: Option<ToolCardRun>,
    summary: Option<TurnSummaryRun>,
    committed_tool_results: Option<HashSet<String>>,
    output_origin:
        Option<crate::services::cluster::intake_router_hook::owner_record::output::Origin>,
    notices: super::input_notices::Projection,
    restart: super::restart_end::Projection,
    pub(super) boot_backlog: Option<super::restart_end::BootBacklog>,
    source: Option<SourceId>,
    #[cfg(unix)]
    live_safety: Option<LiveSafety>,
    classifier_prompts: HashMap<Option<SourceId>, RefusalPrompts>,
    user_uploads: UserUploads,
    owed_coords: Option<HashMap<OwedCoordKey, Option<SettledCoord>>>,
}

impl UnitDeriver {
    pub(super) fn native_notices(
        &mut self,
        port: Option<super::input_notices::NativeNoticeLookup>,
    ) {
        self.notices.native = port;
    }

    pub(super) fn sealed_bytes(&self) -> usize {
        self.seals.sealed_bytes()
    }

    pub fn new(channel: u64, provider: ShadowProvider) -> Self {
        let seals = SealRegistry::default();
        Self {
            channel,
            provider,
            seals,
            cards: None,
            summary: None,
            committed_tool_results: None,
            output_origin: None,
            notices: super::input_notices::Projection::default(),
            restart: super::restart_end::Projection::default(),
            boot_backlog: None,
            source: None,
            #[cfg(unix)]
            live_safety: None,
            classifier_prompts: HashMap::new(),
            user_uploads: UserUploads::default(),
            owed_coords: None,
        }
    }

    pub(crate) fn with_output_origin(
        mut self,
        origin: crate::services::cluster::intake_router_hook::owner_record::output::Origin,
    ) -> Self {
        self.output_origin = Some(origin);
        self
    }

    /// Delivery actors opt in; identity and fork-boundary scratch derivation stays unchanged.
    pub fn with_tool_cards(mut self, inputs: ToolCardInputs) -> Self {
        self.cards = Some(ToolCardRun::new(inputs));
        self
    }

    pub(super) fn restore_tool_cards(
        mut self,
        ledger: &crate::services::tui_o::store::ledger::LedgerState,
    ) -> Self {
        if let Some(cards) = &mut self.cards {
            cards.restore(ledger);
        }
        self
    }

    pub fn with_turn_summary(mut self, inputs: SummaryInputs) -> Self {
        self.summary = Some(TurnSummaryRun::new(self.channel, self.provider, inputs));
        self
    }

    pub(super) fn with_codex_quota_profile(
        mut self,
        profile: fn(&std::path::Path) -> Option<String>,
        check: fn(&str) -> bool,
    ) -> Self {
        if let Some(summary) = &mut self.summary {
            summary.codex_profile_for_sessions = profile;
            summary.codex_subscription_check = check;
        }
        self
    }

    pub(super) fn with_tool_images(mut self, committed: HashSet<String>) -> Self {
        self.committed_tool_results = Some(committed);
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_input_notices_for_test(self, notices: super::input_notices::Projection) -> Self {
        self.with_input_notices(notices)
    }

    pub(crate) fn with_input_notices(mut self, notices: super::input_notices::Projection) -> Self {
        self.notices = notices;
        self
    }

    pub(crate) fn input_notices_enabled(&self) -> bool {
        self.notices.enabled()
    }

    pub(crate) fn take_notice_evidence(
        &mut self,
    ) -> Vec<crate::services::tui_o::store::ledger::input_notices::NoticeEvidence> {
        self.notices.take_evidence()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn derive_scoped(
        &mut self,
        record: &CapturedRecord,
        source: &SourceId,
        version: u32,
        origin: Result<NoticeOrigin, String>,
        logical_session: impl Fn() -> Option<String>,
    ) -> Vec<Derived> {
        let derived = self.derive_with_session(record, version, logical_session);
        self.scope(derived, source, record, origin)
    }

    fn scope(
        &mut self,
        mut derived: Vec<Derived>,
        source: &SourceId,
        record: &CapturedRecord,
        origin: Result<NoticeOrigin, String>,
    ) -> Vec<Derived> {
        let coord = Coord {
            source: source.clone(),
            range: record.start..record.end,
        };
        for item in &mut derived {
            if let Derived::Piece(piece) = item {
                if let Some(ReplyRef::Thinking(at, _) | ReplyRef::Progress(at)) = &mut piece.reply {
                    *at = Some(coord.clone());
                } else {
                    piece.reply = Some(ReplyRef::At(coord.clone()));
                }
            }
        }
        if self.notices.enabled()
            && let Ok(Some(mut piece)) =
                self.notices
                    .project_record(self.channel, self.provider, source, record, origin)
        {
            if let Some(origin) = &self.output_origin {
                piece.output_origin = Some(origin.seal(&piece.payload));
            }
            derived.insert(0, Derived::Piece(piece))
        }
        derived
    }

    /// Names the transcript the next records come from; turn summaries stay per transcript.
    pub(crate) fn enter_source(&mut self, source: &SourceId) {
        if self.source.as_ref() != Some(source) {
            self.source = Some(source.clone());
            self.user_uploads = UserUploads::default();
        }
        if let Some(summary) = &mut self.summary {
            summary.enter(&source.path);
        }
    }

    pub(super) fn upload_input_source(&self) -> Option<&SourceId> {
        self.source
            .as_ref()
            .filter(|_| !self.user_uploads.hashes.is_empty())
    }

    pub(super) fn restart_projection(&mut self) -> &mut super::restart_end::Projection {
        &mut self.restart
    }

    pub(super) fn track_owed_coords(&mut self) {
        self.owed_coords.get_or_insert_with(HashMap::new);
    }

    pub(super) fn owed_coord(&self, item: &Derived) -> Option<SettledCoord> {
        let (key, index) = owed_coord_key(item)?;
        self.owed_coords
            .as_ref()?
            .get(&(key.clone(), index))?
            .clone()
    }

    pub(super) fn forget_owed_coord(&mut self, item: &Derived) {
        if let Some((key, index)) = owed_coord_key(item)
            && let Some(coords) = &mut self.owed_coords
        {
            coords.remove(&(key.clone(), index));
        }
    }

    pub(super) fn retain_owed_coords<'a>(&mut self, items: impl IntoIterator<Item = &'a Derived>) {
        if let Some(coords) = &mut self.owed_coords {
            let pending: HashSet<_> = items.into_iter().filter_map(owed_coord_key).collect();
            coords.retain(|(key, index), _| pending.contains(&(key, *index)));
        }
    }

    pub(super) fn remap_owed_coords(&mut self, from: &SourceId, to: &SourceId) {
        if let Some(coords) = &mut self.owed_coords {
            for coord in coords
                .values_mut()
                .flatten()
                .filter(|coord| &coord.source == from)
            {
                coord.source.clone_from(to);
            }
        }
    }

    #[cfg(unix)]
    pub(super) fn enable_safety_observation(&mut self, through: HashMap<SourceId, u64>) {
        let mut live = LiveSafety::default();
        for (source, end) in through {
            let floor = live.floor(&source);
            *floor = (*floor).max(end);
        }
        self.live_safety = Some(live);
    }

    #[cfg(unix)]
    pub(super) fn take_safety_observations(
        &mut self,
    ) -> Vec<super::actor::native_input::SafetyObservation> {
        self.live_safety
            .as_mut()
            .map_or_else(Vec::new, |live| std::mem::take(&mut live.events))
    }

    pub(super) fn without_safety<R>(&mut self, step: impl FnOnce(&mut Self) -> R) -> R {
        #[cfg(unix)]
        let live = self.live_safety.take();
        let result = step(self);
        #[cfg(unix)]
        {
            self.live_safety = live;
        }
        result
    }

    pub(super) fn derive_owed(
        &mut self,
        (source, key): (&SourceId, &str),
        record: &CapturedRecord,
        version: u32,
        notice_origin: impl Fn() -> Result<NoticeOrigin, String>,
    ) -> Vec<Derived> {
        self.enter_source(source);
        let projection_version = version.max(SAFETY_REFUSAL_IDENTITY_VERSION - 1);
        let mut parsed = self.classify_record(record, projection_version);
        self.restart.observe(
            (self.channel, self.provider),
            (key, source),
            record,
            parsed.as_ref().ok(),
            version,
        );
        if let Some(boot) = &mut self.boot_backlog {
            boot.observe(source, record, parsed.as_ref().ok(), version);
        }
        if version != projection_version
            && let Ok((value, facts)) = &mut parsed
        {
            *facts = classify_with_version(self.provider, value, version);
        }
        let origin = self.notices.enabled().then(|| {
            if needs_origin(record) {
                notice_origin()
            } else {
                Err("input notice candidate absent".into())
            }
        });
        let logical_session = || notice_origin().ok().map(|origin| origin.logical_session);
        let binding_origin = || notice_origin().ok();
        #[cfg(unix)]
        let normal = self.live_safety.is_some()
            && parsed.as_ref().is_ok_and(|(value, _)| {
                use crate::services::agent_protocol::claude_record::{ClaudeKind, ClaudeRecord};
                let row = ClaudeRecord::new(value);
                let success = row.kind == ClaudeKind::Result
                    && value["subtype"] == "success"
                    && value["is_error"] != true;
                let terminal = match row.kind {
                    ClaudeKind::TurnDuration => value["durationMs"].as_u64().is_some(),
                    ClaudeKind::StopSummary => row.quiet_stop_summary().is_some(),
                    _ => success,
                };
                terminal
                    && !row.sidechain
                    && row
                        .session_id()
                        .is_none_or(|session| session == source.session_id)
                    && self
                        .classifier_prompts
                        .get(&self.source)
                        .is_some_and(|prompts| prompts.may_complete(success))
            });
        let derived =
            self.derive_parsed(record, version, (logical_session, binding_origin), parsed);
        #[cfg(unix)]
        if let Some(live) = &mut self.live_safety {
            if record.start >= *live.floor(source) {
                let refusal_key = derived.iter().find_map(|item| match item {
                    Derived::Piece(piece)
                        if piece.unit_key.kind == UnitKind::Body
                            && piece.unit_key.native_key.ends_with("#safety_classifier") =>
                    {
                        Some(piece.unit_key.native_key.clone())
                    }
                    _ => None,
                });
                if (normal || refusal_key.is_some())
                    && let Ok(origin) = notice_origin()
                {
                    *live.floor(source) = record.end;
                    live.events
                        .push(super::actor::native_input::SafetyObservation {
                            origin,
                            refusal_key,
                        });
                }
            }
        }
        let derived = match origin {
            Some(origin) => self.scope(derived, source, record, origin),
            None => derived,
        };
        if let Some(coords) = &mut self.owed_coords {
            for (key, index) in derived.iter().filter_map(owed_coord_key) {
                let coord = SettledCoord::new(source.clone(), record.start..record.end);
                coords
                    .entry((key.clone(), index))
                    .and_modify(|prior| {
                        if prior.as_ref() != Some(&coord) {
                            *prior = None;
                        }
                    })
                    .or_insert(Some(coord));
            }
        }
        derived
    }

    pub(super) fn end_projection(&mut self, ended: &super::restart_end::Ended) -> Vec<Derived> {
        if let Some(boot) = &mut self.boot_backlog {
            boot.physical_end(&ended.source, ended.record.end);
        }
        if self.source.as_ref() == Some(&ended.source) {
            self.user_uploads = UserUploads::default();
        }
        self.classifier_prompts.remove(&Some(ended.source.clone()));
        let bodies = self.seals.end_announced(&ended.source, &ended.release);
        let mut out = self
            .cards
            .as_mut()
            .map(|cards| cards.end_keys(&ended.release))
            .unwrap_or_default();
        if let Some(summary) = &mut self.summary {
            summary.physical_end(&ended.source.path);
        }
        for (key, body) in bodies {
            let bound = ReplyRef::At(Coord {
                source: ended.source.clone(),
                range: body.range,
            });
            let mut parts = self.unit(
                key,
                UnitContent::Payload(body.text),
                None,
                None,
                UnitProjection::PhysicalEnd(body.version),
                None,
            );
            for item in &mut parts {
                if let Derived::Piece(piece) = item {
                    piece.reply = Some(bound.clone());
                }
            }
            out.extend(parts);
        }
        if let Some(origin) = &self.output_origin {
            for item in &mut out {
                if let Derived::Piece(piece) = item {
                    piece.output_origin = Some(origin.seal(&piece.payload));
                }
            }
        }
        out
    }

    /// Units in record order; a repeated key with the same plan (a fork copy) yields nothing.
    pub fn derive(&mut self, record: &CapturedRecord) -> Vec<Derived> {
        self.derive_with_version(record, IDENTITY_VERSION)
    }

    pub fn derive_with_version(
        &mut self,
        record: &CapturedRecord,
        identity_version: u32,
    ) -> Vec<Derived> {
        self.derive_with_session(record, identity_version, || None)
    }

    pub(crate) fn derive_with_session(
        &mut self,
        record: &CapturedRecord,
        identity_version: u32,
        logical_session: impl Fn() -> Option<String>,
    ) -> Vec<Derived> {
        let parsed = self.classify_record(record, identity_version);
        self.derive_parsed(record, identity_version, (logical_session, || None), parsed)
    }

    fn unit_key(&self, native_key: String, kind: UnitKind) -> UnitKey {
        UnitKey {
            channel_id: self.channel,
            provider: self.provider,
            native_key,
            kind,
        }
    }

    fn classify_record(
        &self,
        record: &CapturedRecord,
        version: u32,
    ) -> serde_json::Result<(serde_json::Value, Vec<RecordFact>)> {
        let value = serde_json::from_slice(&record.line)?;
        let facts = classify_with_version(self.provider, &value, version);
        Ok((value, facts))
    }

    fn derive_parsed(
        &mut self,
        record: &CapturedRecord,
        identity_version: u32,
        origins: (
            impl Fn() -> Option<String>,
            impl Fn() -> Option<NoticeOrigin>,
        ),
        parsed: serde_json::Result<(serde_json::Value, Vec<RecordFact>)>,
    ) -> Vec<Derived> {
        let (value, facts) = match parsed {
            Ok(parsed) => parsed,
            Err(_) if record.line.iter().all(u8::is_ascii_whitespace) => return Vec::new(),
            Err(error) => {
                return vec![Derived::Blocked {
                    reason: format!("unparseable record at {}: {error}", record.start),
                }];
            }
        };
        if let Some(summary) = &mut self.summary {
            summary.observe(&value);
        }
        let mut out = Vec::new();
        let mut tools = if let Some(cards) = &mut self.cards {
            out.extend(cards.observe(&value));
            cards.tools(self.provider, &value).into_iter()
        } else {
            Vec::new().into_iter()
        };
        let mut images = HashMap::<_, Vec<_>>::new();
        if let Some(committed) = &self.committed_tool_results {
            for image in tool_images::extract(self.provider, &value) {
                if !committed.contains(&image.call_id) {
                    images.entry(image.call_id).or_default().push(image.body);
                }
            }
        }
        out.extend(self.classifier_notice(&value, identity_version));
        let track_uploads = self.committed_tool_results.is_some()
            && self.source.as_ref().is_some_and(|source| {
                self.provider != ShadowProvider::Claude
                    || (!crate::services::tui_turn_state::claude_sidechain_record(&value)
                        && value["sessionId"]
                            .as_str()
                            .is_none_or(|session| session == source.session_id.as_str()))
            });
        for fact in facts {
            match fact {
                RecordFact::Unit(native_key, kind, content) => {
                    let unit_key = self.unit_key(native_key, kind);
                    let meta = (kind == UnitKind::Tool).then(|| tools.next()).flatten();
                    if track_uploads
                        && !self.user_uploads.hashes.is_empty()
                        && let Some(meta) = &meta
                    {
                        self.user_uploads.calls.insert(meta.id.clone());
                    }
                    let failed = match self.provider {
                        ShadowProvider::Claude => Some(matches!(content, UnitContent::Payload(_))),
                        ShadowProvider::Codex => value
                            .pointer("/payload/is_error")
                            .or_else(|| value.pointer("/payload/isError"))
                            .and_then(serde_json::Value::as_bool)
                            .filter(|failed| *failed)
                            .or_else(|| code_mode_exec_failed(&value)),
                        ShadowProvider::Antigravity => None,
                    };
                    let bodies = (kind == UnitKind::ToolResult)
                        .then(|| images.remove(&unit_key.native_key))
                        .flatten()
                        .map(|bodies| (bodies, track_uploads));
                    out.extend(self.unit(
                        unit_key,
                        content,
                        meta,
                        failed,
                        UnitProjection::Record(identity_version),
                        bodies,
                    ));
                }
                RecordFact::Blocked(reason) => out.push(Derived::Blocked { reason }),
                RecordFact::UnplacedResumeChrome => {
                    out.push(Derived::SkipResumeChrome { at: record.start });
                }
                RecordFact::Announced(native_key, kind) => {
                    if self.provider == ShadowProvider::Codex && codex_async_question(&value) {
                        continue;
                    }
                    let unit_key = self.unit_key(native_key, kind);
                    let body = self.source.as_ref().map(|source| {
                        let body = (self.provider == ShadowProvider::Codex
                            && kind == UnitKind::Body)
                            .then(|| codex_announced_body(&value))
                            .flatten()
                            .map(|text| AnnouncedBody {
                                range: record.start..record.end,
                                version: identity_version,
                                text,
                            });
                        (source, body)
                    });
                    self.seals.announce(unit_key, body);
                }
                boundary @ (RecordFact::Prompt(..)
                | RecordFact::TurnStart(..)
                | RecordFact::Idle(..)) => {
                    if track_uploads {
                        self.observe_upload_boundary(&boundary, &value);
                    }
                    if let Some(cards) = &mut self.cards {
                        out.extend(cards.close());
                    }
                    if let Some(summary) = &mut self.summary {
                        match boundary {
                            RecordFact::Prompt(true, _) => summary.prompt(&value),
                            RecordFact::TurnStart(id) => {
                                summary.start(&value, id, self.source.as_ref())
                            }
                            RecordFact::Idle(id) => out.extend(summary.close(
                                &value,
                                id.as_deref(),
                                (self.source.as_ref(), identity_version),
                                (&origins.0, &origins.1),
                            )),
                            _ => {}
                        }
                    }
                }
                RecordFact::Assistant => {
                    if let Some(summary) = &mut self.summary {
                        summary.assistant(&value);
                    }
                }
            }
        }
        if let Some(origin) = &self.output_origin {
            for item in &mut out {
                if let Derived::Piece(piece) | Derived::Image(piece, _) = item {
                    piece.output_origin = Some(origin.seal(&piece.payload));
                }
            }
        }
        out
    }

    fn observe_upload_boundary(&mut self, boundary: &RecordFact, row: &serde_json::Value) {
        match boundary {
            RecordFact::TurnStart(turn) => {
                self.user_uploads = UserUploads {
                    turn: turn.clone(),
                    ..UserUploads::default()
                };
            }
            RecordFact::Idle(end)
                if end.is_none() || self.user_uploads.turn.as_ref() == end.as_ref() =>
            {
                self.user_uploads = UserUploads::default();
            }
            RecordFact::Prompt(claude, text) => {
                let user_input = if *claude {
                    TuiTurnState::claude_prompt_id(row).is_some()
                } else {
                    crate::services::tui_prompt_dedupe::extract_codex_rollout_user_prompt(row)
                        .is_some()
                };
                if user_input {
                    self.user_uploads.calls.clear();
                    self.user_uploads.hashes = user_upload_hashes(self.channel, text);
                }
            }
            _ => {}
        }
    }

    pub fn classifier_target(&mut self, row: &serde_json::Value) -> Option<String> {
        self.classifier_target_for_version(row, IDENTITY_VERSION)
    }

    pub fn classifier_target_for_version(
        &mut self,
        row: &serde_json::Value,
        version: u32,
    ) -> Option<String> {
        if self.provider != ShadowProvider::Claude {
            return None;
        }
        let source = &self.source;
        let session = source.as_ref().map(|source| source.session_id.as_str());
        let prompts = self.classifier_prompts.entry(source.clone()).or_default();
        let target = prompts.observe(row, session, version);
        if prompts.is_empty() {
            self.classifier_prompts.remove(source);
        }
        target
    }

    fn classifier_notice(&mut self, row: &serde_json::Value, version: u32) -> Vec<Derived> {
        let Some(target) = self.classifier_target_for_version(row, version) else {
            return Vec::new();
        };
        if version < crate::services::tui_o::shadow::SAFETY_CLASSIFIER_VERSION {
            return Vec::new();
        }
        let native_key = format!("{target}#safety_classifier");
        if version >= SAFETY_REFUSAL_IDENTITY_VERSION && self.sealed(&native_key, UnitKind::Body) {
            return Vec::new();
        }
        let notice = if version >= SAFETY_REFUSAL_IDENTITY_VERSION {
            "Claude의 응답이 안전 분류기에 의해 중단되었습니다. 다른 요청으로 이어서 입력해 주세요."
        } else {
            "Claude의 응답이 안전 분류기에 의해 중단되었습니다."
        };
        if !self.classifier_prompts.contains_key(&self.source)
            && let (Some(summary), Some(source)) = (&mut self.summary, &self.source)
        {
            summary.physical_end(&source.path);
        }
        self.unit(
            UnitKey {
                channel_id: self.channel,
                provider: self.provider,
                native_key,
                kind: UnitKind::Body,
            },
            UnitContent::Payload(notice.into()),
            None,
            None,
            UnitProjection::Record(version),
            None,
        )
    }

    /// Whether a unit with this native key was already derived or announced here.
    pub fn knows(&self, native_key: &str, kind: UnitKind) -> bool {
        self.seals.knows(&self.unit_key(native_key.into(), kind))
    }

    /// Whether a unit with this native key was already derived here.
    pub fn sealed(&self, native_key: &str, kind: UnitKind) -> bool {
        self.seals
            .is_sealed(&self.unit_key(native_key.into(), kind))
    }

    /// An announced unit whose sealing record is still to come keeps its spool from GC.
    pub fn has_unsealed(&self) -> bool {
        !self.seals.unsealed().is_empty()
    }

    pub(super) fn tool_card_debt(&self) -> usize {
        self.cards.as_ref().map_or(0, ToolCardRun::projection_debt)
    }

    pub(super) fn has_pending_projection_probe(&self) -> bool {
        self.tool_card_debt() > 0
            || self
                .summary
                .as_ref()
                .is_some_and(|run| run.has_pending_projection_probe())
    }

    pub(super) fn notice_can_owe(&self, record: &CapturedRecord) -> bool {
        self.notices.enabled() && needs_origin(record)
    }

    pub(super) fn independent_replay_tail(
        (channel_id, provider): (u64, ShadowProvider),
        record: &CapturedRecord,
        version: u32,
        ledger: &crate::services::tui_o::store::ledger::LedgerState,
    ) -> bool {
        let Ok(value) = serde_json::from_slice(&record.line) else {
            return false;
        };
        classify_with_version(provider, &value, version)
            .into_iter()
            .all(|fact| {
                let (RecordFact::Unit(native_key, kind, _)
                | RecordFact::Announced(native_key, kind)) = fact
                else {
                    return true;
                };
                let key = UnitKey {
                    channel_id,
                    provider,
                    native_key,
                    kind,
                };
                ledger.excluded(&key).is_none() && ledger.latest_piece(&key, 0).is_none()
            })
    }

    pub(super) fn replay_projection(&self) -> u8 {
        u8::from(self.notices.enabled())
            | (u8::from(self.cards.is_some()) << 1)
            | (u8::from(self.summary.is_some()) << 2)
            | (u8::from(self.committed_tool_results.is_some()) << 3)
    }

    pub(super) fn ready_to_certify(&self, source: &SourceId) -> bool {
        !self.has_unsealed()
            && self.tool_card_debt() == 0
            && self
                .summary
                .as_ref()
                .is_none_or(|run| !run.needs_source_history(&source.path))
            && self.upload_input_source().is_none()
            && !self.classifier_prompts.contains_key(&Some(source.clone()))
            && !self.restart.needs_source_history(source)
    }

    pub(super) fn replay_closed_at(&self, key: &str, through: u64) -> bool {
        self.restart.closed_at(key, through)
    }

    pub(super) fn requires_source_history(&self, source: &SourceId) -> bool {
        self.restart.needs_source_history(source)
    }

    pub(super) fn has_pending_parked_projection(&self, path: &std::path::Path) -> bool {
        self.tool_card_debt() > 0
            || self
                .summary
                .as_ref()
                .is_some_and(|run| run.has_pending_source(path))
    }

    fn unit(
        &mut self,
        unit_key: UnitKey,
        content: UnitContent,
        meta: Option<ToolMeta>,
        failed: Option<bool>,
        projection: UnitProjection,
        images: Option<(Vec<ImageBody>, bool)>,
    ) -> Vec<Derived> {
        let identity_version = match projection {
            UnitProjection::Record(version) | UnitProjection::PhysicalEnd(version) => version,
        };
        let normal = matches!(projection, UnitProjection::Record(_));
        if self.cards.is_some()
            && unit_key.kind == UnitKind::Tool
            && unit_key.native_key.contains('#')
        {
            return vec![Derived::Blocked {
                reason: "native tool key contains reserved card separator".into(),
            }];
        }
        // Keep the pre-repair seal for repeated native keys across the spool version boundary.
        let planned =
            match plan_with_version(&content, identity_version.min(THINKING_LABEL_VERSION)) {
                Ok(planned) => planned,
                Err(reason) => return vec![Derived::Blocked { reason }],
            };
        match self.seals.seal(&unit_key, &planned) {
            SealOutcome::First => {}
            SealOutcome::Repeat => return Vec::new(),
            // A later result for the same call keeps the first seal.
            SealOutcome::Conflict if unit_key.kind == UnitKind::ToolResult => return Vec::new(),
            SealOutcome::Conflict => {
                let reason = format!("sealed unit {} reappeared changed", unit_key.native_key);
                return vec![Derived::Blocked { reason }];
            }
        }
        let mut out = self
            .summary
            .as_mut()
            .filter(|_| normal)
            .map(|summary| summary.first(&unit_key))
            .unwrap_or_default();
        // Card actors record membership now; identity-only derivation keeps panel dispositions.
        if unit_key.kind == UnitKind::Tool {
            if let (Some(cards), Some(meta)) = (&mut self.cards, meta) {
                out.extend(cards.tool(unit_key, meta));
                return out;
            }
            let reason = TOOL_CALL_PANEL.into();
            out.push(Derived::Excluded { unit_key, reason });
            return out;
        }
        // Keep the native identity and original seal above for replay and fork comparisons.
        if unit_key.kind == UnitKind::ToolResult {
            let reason = TOOL_RESULT_INTERNAL.into();
            let id = unit_key.native_key.clone();
            if let Some((bodies, track_uploads)) = images {
                let uploads = (track_uploads && self.user_uploads.calls.contains(&id))
                    .then_some(&self.user_uploads.hashes);
                out.extend(
                    bodies
                        .into_iter()
                        .filter_map(|body| image_work(&unit_key, body, uploads)),
                );
            }
            out.push(Derived::Excluded { unit_key, reason });
            if let Some(cards) = &mut self.cards {
                cards.resolve(&id, failed);
            }
            return out;
        }
        if normal
            && unit_key.kind != UnitKind::Recap
            && matches!(planned, UnitPlan::Pieces(_))
            && let Some(cards) = &mut self.cards
        {
            out.extend(cards.close());
        }
        let exclusion = match (planned, unit_key.kind, &content) {
            (UnitPlan::Excluded(reason), _, _) => Some(reason),
            (_, UnitKind::Body, UnitContent::Payload(text)) if is_no_reply_only(text) => {
                Some("no_reply")
            }
            _ => None,
        };
        if let Some(reason) = exclusion {
            out.push(Derived::Excluded {
                unit_key,
                reason: reason.into(),
            });
            return out;
        }
        let (pieces, labelled) = split_payload(&content, identity_version);
        let piece = |(index, (payload, _))| {
            Derived::Piece(PieceWork {
                tool_card_members: Vec::new(),
                output_origin: None,
                unit_key: unit_key.clone(),
                index: u32::try_from(index).unwrap_or(u32::MAX),
                payload,
                notice_origin: None,
                reply: match &content {
                    UnitContent::Thinking(_) => {
                        Some(ReplyRef::Thinking(None, labelled && index == 0))
                    }
                    UnitContent::Progress(_) => Some(ReplyRef::Progress(None)),
                    _ => None,
                },
            })
        };
        out.extend(pieces.into_iter().enumerate().map(piece));
        out
    }
}

fn user_upload_hashes(channel: u64, prompt: &str) -> HashSet<String> {
    let channel = channel.to_string();
    prompt
        .lines()
        .filter_map(|line| {
            let record = line.strip_prefix("[File uploaded] ")?;
            let mut fields = serde_json::Deserializer::from_str(record).into_iter::<String>();
            fields.next()?.ok()?;
            let upload = record.get(fields.byte_offset()..)?.strip_prefix(" → ")?;
            let (path, size) = upload.strip_suffix(" bytes)")?.rsplit_once(" (")?;
            size.parse::<u64>().ok()?;
            crate::services::cluster::attachment_transfer::materialize::uploaded_hash(
                &channel,
                Path::new(path),
            )
        })
        .collect()
}

fn image_work(
    result: &UnitKey,
    body: ImageBody,
    uploads: Option<&HashSet<String>>,
) -> Option<Derived> {
    let (sha256, media_type, bytes) = match body {
        ImageBody::Inline {
            sha256,
            media_type,
            bytes,
        } => (sha256, media_type, bytes),
        ImageBody::Omitted(reason) => {
            tracing::info!(channel = result.channel_id, call_id = %result.native_key,
                reason = reason.as_str(), "[tui_o] tool image omitted");
            return None;
        }
    };
    let ext = media_type.strip_prefix("image/")?;
    let filename = format!("{}.{ext}", &sha256[..12]);
    let piece = PieceWork {
        tool_card_members: Vec::new(),
        unit_key: UnitKey {
            native_key: format!("image:{sha256}"),
            kind: UnitKind::ToolImage,
            ..result.clone()
        },
        index: 0,
        payload: format!("-# 🖼️ {filename}"),
        output_origin: None,
        notice_origin: None,
        reply: None,
    };
    Some(Derived::Image(
        piece,
        Arc::new(ImageAttachment {
            already_uploaded: uploads.is_some_and(|hashes| hashes.contains(&sha256)),
            sha256,
            bytes,
            filename,
        }),
    ))
}

// Async question UI has no response_item Body that could seal its announcement.
fn codex_async_question(value: &serde_json::Value) -> bool {
    let item = &value["payload"]["item"];
    value["type"] == "event_msg"
        && value["payload"]["type"] == "item_completed"
        && item["type"] == "AgentMessage"
        && item["delivery"] == "async"
        && item["id"].as_str().is_some_and(|id| !id.is_empty())
        && item.get("text").is_none()
        && item["questions"].as_array().is_some_and(|questions| {
            !questions.is_empty()
                && questions
                    .iter()
                    .all(|question| question["title"].is_string())
                && item
                    .get("content")
                    .is_none_or(|content| codex_rendered_question(questions, content))
        })
}

// Older rollouts also stored the single-question UI's title and option list as Text.
fn codex_rendered_question(questions: &[serde_json::Value], content: &serde_json::Value) -> bool {
    let ([question], Some([part])) = (questions, content.as_array().map(Vec::as_slice)) else {
        return false;
    };
    let (Some(title), Some(options), Some(text)) = (
        question["title"].as_str(),
        question["options"].as_array(),
        part["text"].as_str(),
    ) else {
        return false;
    };
    if part["type"] != "Text" || options.is_empty() {
        return false;
    }
    let mut rendered = title.to_owned();
    for option in options {
        let Some(option) = option.as_str() else {
            return false;
        };
        rendered.push_str("\n- ");
        rendered.push_str(option);
    }
    text == rendered
}

// Code-mode `exec` reports only the script's outcome; a completed script may still hold a
// failed command, so only a script failure decides the card result.
fn code_mode_exec_failed(value: &serde_json::Value) -> Option<bool> {
    let output = value.pointer("/payload/output/0/text")?.as_str()?;
    (value.pointer("/payload/type")?.as_str()? == "custom_tool_call_output"
        && output.lines().next()? == "Script failed")
        .then_some(true)
}

#[cfg(all(test, unix))]
mod safety_observation_tests {
    use super::*;
    use crate::services::tui_o::shadow::SourceRange;
    use serde_json::{Value, json};

    #[test]
    fn direct_refusals_and_success_follow_live_transcript_not_ticket_or_boot_replay() {
        let source = SourceId {
            path: "claude.jsonl".into(),
            session_id: "s".into(),
            dev: 1,
            ino: 2,
        };
        let prompt = |id| json!({"type":"user", "uuid":id, "message":{"content":"prompt"}});
        let refused = |id| {
            json!({
                "type":"system", "subtype":"model_refusal_no_fallback", "refusedUserMessageUuid":id
            })
        };
        let api = json!({
            "type":"assistant", "uuid":"api", "isApiErrorMessage":true,
            "message":{"stop_reason":"refusal", "content":[{"type":"text","text":"refusal"}]}
        });
        let ok = json!({"type":"result", "subtype":"success", "is_error":false});
        let mut deriver = UnitDeriver::new(17, ShadowProvider::Claude);
        let row = |deriver: &mut UnitDeriver, start, value: &Value| {
            let record = CapturedRecord {
                start,
                end: start + 1,
                line: value.to_string().into_bytes(),
            };
            deriver.derive_owed((&source, "one"), &record, IDENTITY_VERSION, || {
                Ok(NoticeOrigin {
                    record: SourceRange {
                        source: source.clone(),
                        start,
                        end: start + 1,
                    },
                    logical_session: "pane".into(),
                    binding_seq: 1,
                    execution_nonce: "execution".into(),
                })
            })
        };
        row(&mut deriver, 0, &prompt("spooled"));
        row(&mut deriver, 1, &refused("spooled"));
        assert!(deriver.take_safety_observations().is_empty());

        deriver.enable_safety_observation(HashMap::from([(source.clone(), 5)]));
        row(&mut deriver, 2, &prompt("uncaptured-at-boot"));
        row(&mut deriver, 3, &refused("uncaptured-at-boot"));
        assert!(deriver.take_safety_observations().is_empty());
        row(&mut deriver, 4, &prompt("synthetic-tail"));
        let synthetic =
            deriver.without_safety(|deriver| row(deriver, 5, &refused("synthetic-tail")));
        assert!(synthetic.iter().any(|item| matches!(item,
            Derived::Piece(piece) if piece.unit_key.native_key == "synthetic-tail#safety_classifier"
        )));
        assert!(deriver.take_safety_observations().is_empty());

        row(&mut deriver, 6, &prompt("first"));
        row(&mut deriver, 7, &refused("first"));
        row(&mut deriver, 8, &api);
        row(&mut deriver, 9, &ok);
        row(&mut deriver, 10, &prompt("second"));
        row(&mut deriver, 11, &api);
        row(&mut deriver, 12, &prompt("normal"));
        row(&mut deriver, 13, &ok);
        row(&mut deriver, 14, &ok);
        row(&mut deriver, 6, &prompt("first"));
        row(&mut deriver, 7, &refused("first"));
        row(&mut deriver, 9, &ok);
        let events = deriver.take_safety_observations();
        assert_eq!(
            events
                .iter()
                .map(|event| event.refusal_key.as_deref())
                .collect::<Vec<_>>(),
            [
                Some("first#safety_classifier"),
                Some("second#safety_classifier"),
                None
            ],
        );
        assert_eq!(
            events
                .iter()
                .map(|event| event.origin.record.start)
                .collect::<Vec<_>>(),
            [7, 11, 13],
        );
    }
}
