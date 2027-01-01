use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use super::input_notices::{NoticeOrigin, needs_origin};
use super::reply_anchor::{Coord, FinalAnswer, ReplyRef};
pub use super::tool_cards::ToolCardInputs;
use super::tool_cards::{ToolCardRun, ToolMeta};
use super::tool_images::{self, ImageBody, image_label};
pub use super::turn_summary::SummaryInputs;
use super::turn_summary::TurnSummaryRun;
use crate::domain::tool_summary::code_mode::ShownUploads;
use crate::services::agent_protocol::claude_record::{ClaudeRecord, OpenPrompts};
use crate::services::cluster::attachment_transfer::materialize::is_channel_upload;
use crate::services::tui_o::shadow::identity::{
    RecordFact, UnitContent, classify_with_version, claude_tool_failed, codex_announced_body,
    codex_async_key, codex_async_question,
};
use crate::services::tui_o::shadow::seal::{AnnouncedBody, SealOutcome, SealRegistry};
use crate::services::tui_o::shadow::unit_plan::{UnitPlan, plan_with_version, split_payload};
use crate::services::tui_o::shadow::{
    CapturedRecord, IDENTITY_VERSION, SAFETY_REFUSAL_VERSION, ShadowProvider, SourceId,
    THINKING_LABEL_VERSION, UnitKey, UnitKeyRef, UnitKind,
};
use crate::services::tui_o::store::ledger::{
    CardSnapshot, NativeExclusions, ResultKey, SettledCoord, prefix,
};
use crate::utils::format::is_no_reply_only;

use crate::services::tui_o::store::ledger::exclusion_reason::THINKING_OFF;
pub use crate::services::tui_o::store::ledger::exclusion_reason::{
    TOOL_CALL_CARD, TOOL_CALL_PANEL, TOOL_RESULT_INTERNAL,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PieceWork {
    pub tool_card_members: Vec<String>,
    pub unit_key: UnitKey,
    pub index: u32,
    pub payload: String,
    pub summary: Option<crate::services::turn_summary_line::Outcome>,
    pub notice_origin: Option<Box<super::input_notices::NoticeOrigin>>,
    pub reply: Option<super::reply_anchor::ReplyRef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageAttachment {
    pub(super) sha256: String,
    pub(super) bytes: Vec<u8>,
    pub(super) filename: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Derived {
    Piece(PieceWork),
    Image(PieceWork, Arc<ImageAttachment>),
    SkipResumeChrome { at: u64 },
    Excluded { unit_key: UnitKey, reason: String },
    Blocked { reason: String },
}

pub(super) type FinishedAnswer = (i64, Option<i64>, (UnitKey, u32, String));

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

#[derive(Clone, Copy)]
enum UnitProjection {
    Record(u32),
    Final(u32, Option<i64>),
    PhysicalEnd(u32),
}

pub(super) struct Disposed {
    hashes: Box<[u64]>,
    calls: Arc<CardSnapshot>,
}

impl Disposed {
    pub(super) fn contains(&self, key: &UnitKey) -> bool {
        self.calls
            .get(&prefix(key))
            .is_some_and(|calls| calls.excluded(ResultKey::parse(&key.native_key)))
            || self
                .hashes
                .binary_search(&UnitKeyRef::from(key).unit_hash())
                .is_ok()
    }
}

pub struct UnitDeriver {
    channel: u64,
    provider: ShadowProvider,
    seals: SealRegistry,
    pub(super) cards: Option<ToolCardRun>,
    pub(super) summary: Option<TurnSummaryRun>,
    committed_tool_results: Option<NativeExclusions>,
    image_summaries: HashMap<String, String>,
    notices: super::input_notices::Projection,
    restart: super::restart_end::Projection,
    pub(super) boot_backlog: Option<super::restart_end::BootBacklog>,
    source: Option<SourceId>,
    classifier_prompts: HashMap<Option<SourceId>, OpenPrompts>,
    upload_reads: HashMap<String, (Option<SourceId>, ShownUploads)>,
    started_bodies: HashSet<UnitKey>,
    thinking: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    owed_coords: Option<HashMap<OwedCoordKey, Option<SettledCoord>>>,
}

impl UnitDeriver {
    pub(super) fn native_notices(
        &mut self,
        port: Option<super::input_notices::NativeNoticeLookup>,
    ) {
        self.notices.native = port;
    }

    pub(super) fn provider(&self) -> ShadowProvider {
        self.provider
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
            image_summaries: HashMap::new(),
            notices: super::input_notices::Projection::default(),
            restart: super::restart_end::Projection::default(),
            boot_backlog: None,
            source: None,
            classifier_prompts: HashMap::new(),
            upload_reads: HashMap::new(),
            started_bodies: HashSet::new(),
            thinking: None,
            owed_coords: None,
        }
    }

    pub fn with_tool_cards(mut self, inputs: ToolCardInputs) -> Self {
        self.cards = Some(ToolCardRun::new(inputs));
        self
    }

    pub(super) fn with_thinking_switch(
        mut self,
        switch: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        self.thinking = Some(switch);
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

    pub(super) fn restore_started_bodies(
        &mut self,
        ledger: &crate::services::tui_o::store::ledger::LedgerState,
    ) {
        self.started_bodies = ledger.started_bodies(codex_async_key);
    }

    pub fn with_turn_summary(mut self, inputs: SummaryInputs) -> Self {
        let calls = self
            .cards
            .as_ref()
            .map(|cards| cards.calls.clone())
            .unwrap_or_default();
        self.summary = Some(TurnSummaryRun::new(
            self.channel,
            self.provider,
            inputs.turn_marks,
            Disposed {
                hashes: inputs.disposed.into_iter().collect(),
                calls,
            },
            inputs.context_window,
        ));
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

    pub(super) fn with_tool_images(mut self, committed: NativeExclusions) -> Self {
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
        bind_replies(&mut derived, source, record.start..record.end);
        if self.notices.enabled()
            && let Ok(Some(piece)) =
                self.notices
                    .project_record(self.channel, self.provider, source, record, origin)
        {
            derived.insert(0, Derived::Piece(piece))
        }
        derived
    }

    pub(crate) fn enter_source(&mut self, source: &SourceId) {
        if self.source.as_ref() != Some(source) {
            self.source = Some(source.clone());
        }
        if let Some(summary) = &mut self.summary {
            summary.enter(source);
        }
    }

    fn forget_upload_reads(&mut self, source: &SourceId) {
        self.upload_reads
            .retain(|_, (origin, _)| origin.as_ref() != Some(source));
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

    pub(super) fn derive_owed(
        &mut self,
        (source, key): (&SourceId, &str),
        record: &CapturedRecord,
        version: u32,
        notice_origin: impl Fn() -> Result<NoticeOrigin, String>,
        prompt_execution: impl Fn(&serde_json::Value) -> Option<String>,
    ) -> Vec<Derived> {
        self.enter_source(source);
        let mut parsed = self.classify_record(record, IDENTITY_VERSION);
        self.restart.observe(
            (self.channel, self.provider),
            (source, key),
            record,
            parsed.as_ref().ok(),
        );
        if let Some(boot) = &mut self.boot_backlog {
            boot.observe(source, record, parsed.as_ref().ok(), version);
        }
        if version != IDENTITY_VERSION
            && let Ok((value, facts)) = &mut parsed
        {
            *facts = classify_with_version(self.provider, value, version);
        }
        let origin = if self.notice_can_owe(record) {
            notice_origin()
        } else {
            Err("input notice candidate absent".into())
        };
        let logical_session = || notice_origin().ok().map(|origin| origin.logical_session);
        let binding_origin = || notice_origin().ok();
        let derived = self.derive_parsed(
            record,
            version,
            (logical_session, binding_origin, prompt_execution),
            parsed,
        );
        let derived = self.scope(derived, source, record, origin);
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

    pub(super) fn close_turn(&mut self, source: &SourceId) {
        self.classifier_prompts.remove(&Some(source.clone()));
        if let Some(summary) = &mut self.summary {
            summary.physical_end(&source.path);
        }
    }

    pub(super) fn expire_turn(&mut self, source: &SourceId, path_is_live: bool) {
        self.seals.forget(source);
        self.restart.forget(source);
        self.forget_upload_reads(source);
        if path_is_live {
            self.classifier_prompts.remove(&Some(source.clone()));
        } else {
            self.close_turn(source);
        }
    }

    pub(super) fn end_projection(&mut self, ended: &super::restart_end::Ended) -> Vec<Derived> {
        if let Some(boot) = &mut self.boot_backlog {
            boot.physical_end(&ended.source, ended.record.end);
        }
        self.forget_upload_reads(&ended.source);
        let summary = self.failure_summary(ended);
        self.close_turn(&ended.source);
        let bodies = self.seals.end_announced(&ended.source, &ended.release);
        let mut out = self
            .cards
            .as_mut()
            .map(|cards| cards.end_keys(&ended.release))
            .unwrap_or_default();
        out.extend(summary);
        for (key, body) in bodies {
            let mut parts = self.unit(
                key,
                UnitContent::Payload(body.text),
                None,
                None,
                UnitProjection::PhysicalEnd(body.version),
                None,
            );
            bind_replies(&mut parts, &ended.source, body.range);
            out.extend(parts);
        }
        out
    }

    fn failure_summary(&mut self, ended: &super::restart_end::Ended) -> Vec<Derived> {
        let Some(((closer, row), summary)) = ended.failure.as_ref().zip(self.summary.as_mut())
        else {
            return Vec::new();
        };
        summary.enter(&ended.source);
        let mut derived = summary.close(
            closer,
            None,
            (Some(&ended.source), IDENTITY_VERSION),
            (|| None, || None),
        );
        bind_replies(&mut derived, &ended.source, row.clone());
        derived
    }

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

    pub fn derive_with_session(
        &mut self,
        record: &CapturedRecord,
        identity_version: u32,
        logical_session: impl Fn() -> Option<String>,
    ) -> Vec<Derived> {
        let parsed = self.classify_record(record, identity_version);
        self.derive_parsed(
            record,
            identity_version,
            (logical_session, || None, |_| None),
            parsed,
        )
    }

    fn cell_key(&self, cell: &str) -> String {
        let source = self.source.as_ref().map(super::super::shadow::source_key);
        format!("cell:{}:{cell}", source.unwrap_or_default())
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
            impl Fn(&serde_json::Value) -> Option<String>,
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
            let is_upload = |path: &str| is_channel_upload(self.channel, Path::new(path));
            let cwd = Path::new(
                self.cards
                    .as_ref()
                    .and_then(|c| c.cwd.as_deref())
                    .unwrap_or(""),
            );
            let is_private = |path: &str| {
                crate::config::runtime_root().is_none_or(|root| {
                    crate::services::image_format::is_private_image(&root, &cwd.join(path))
                })
            };
            let mut opened =
                tool_images::opened_uploads(self.provider, &value, is_upload, is_private);
            if let Some((call, cell)) = tool_images::waited_cell(&value)
                && let Some((_, uploads)) = self.upload_reads.remove(&self.cell_key(&cell))
            {
                opened.push((call, uploads));
            }
            for (call, uploads) in opened {
                if matches!(uploads, ShownUploads::Private) && !committed.contains(call) {
                    out.push(Derived::Excluded {
                        unit_key: self.unit_key(call.to_owned(), UnitKind::ToolResult),
                        reason: TOOL_RESULT_INTERNAL.into(),
                    });
                }
                self.upload_reads
                    .insert(call.to_owned(), (self.source.clone(), uploads));
            }
        }
        out.extend(self.classifier_notice(&value, identity_version));
        for fact in facts {
            match fact {
                RecordFact::Unit(native_key, kind, content) => {
                    let unit_key = self.unit_key(native_key, kind);
                    let meta = (kind == UnitKind::Tool).then(|| tools.next()).flatten();
                    let failed = match self.provider {
                        ShadowProvider::Claude => claude_tool_failed(&value, &content),
                        ShadowProvider::Codex => value
                            .pointer("/payload/is_error")
                            .or_else(|| value.pointer("/payload/isError"))
                            .and_then(serde_json::Value::as_bool)
                            .filter(|failed| *failed)
                            .or_else(|| code_mode_exec_failed(&value)),
                    };
                    let bodies = (kind == UnitKind::ToolResult)
                        .then(|| {
                            let uploads = self.upload_reads.remove(&unit_key.native_key);
                            if let Some(cell) = tool_images::running_cell(&value)
                                && let Some(reads) = &uploads
                            {
                                self.upload_reads.insert(self.cell_key(cell), reads.clone());
                            }
                            let bodies = images.remove(&unit_key.native_key)?;
                            Some(without_uploads(bodies, uploads.map(|(_, reads)| reads)))
                        })
                        .flatten();
                    let projection = if kind == UnitKind::Body
                        && match self.provider {
                            ShadowProvider::Codex => {
                                value["payload"]["phase"] == "final_answer"
                                    || value["payload"]["item"]["phase"] == "final_answer"
                            }
                            ShadowProvider::Claude => value["message"]["stop_reason"] == "end_turn",
                        } {
                        UnitProjection::Final(
                            identity_version,
                            super::turn_summary::timestamp(&value).map(|t| t.timestamp_millis()),
                        )
                    } else {
                        UnitProjection::Record(identity_version)
                    };
                    out.extend(self.unit(unit_key, content, meta, failed, projection, bodies));
                    if (kind == UnitKind::Tool || value["payload"]["phase"] == "commentary")
                        && let Some(summary) = &mut self.summary
                    {
                        summary.clear_answer();
                    }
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
                    if let Some(cards) = &mut self.cards {
                        self.image_summaries.clear();
                        out.extend(cards.close_turn());
                    }
                    if let Some(summary) = &mut self.summary {
                        match boundary {
                            RecordFact::Prompt(true, _) => {
                                out.extend(
                                    summary.prompt(&value, record.start, || (origins.2)(&value)),
                                )
                            }
                            RecordFact::TurnStart(id) => summary.start(&value, id, record.start),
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
                        summary.assistant(&value, record.start);
                    }
                }
            }
        }
        if let Some(run) = self
            .summary
            .as_mut()
            .and_then(TurnSummaryRun::current_thoughts)
        {
            let codex_commentary = self.provider == ShadowProvider::Codex
                && value["type"] == "response_item"
                && value["payload"]["role"] == "assistant"
                && value["payload"]["phase"] == "commentary";
            for item in &out {
                if let Derived::Piece(p) = item
                    && p.unit_key.kind == UnitKind::Body
                    && (codex_commentary || matches!(p.reply, Some(ReplyRef::Thinking(..))))
                    && super::translate::needs_translation(&p.payload)
                {
                    run.pending
                        .push((p.unit_key.clone(), p.index, p.payload.clone()));
                }
            }
        }
        out
    }

    pub fn classifier_target(&mut self, row: &serde_json::Value, version: u32) -> Option<String> {
        if self.provider != ShadowProvider::Claude {
            return None;
        }
        let row = ClaudeRecord::new(row);
        let source = &self.source;
        let foreign = source
            .as_ref()
            .zip(row.session_id())
            .is_some_and(|(source, session)| source.session_id != session);
        let keyed_only = version < SAFETY_REFUSAL_VERSION;
        if foreign || (keyed_only && row.api_refusal()) {
            return None;
        }
        if keyed_only && row.root_prompt() {
            self.classifier_prompts.remove(source);
        }
        let prompts = self.classifier_prompts.entry(source.clone()).or_default();
        let target = prompts.refused(row);
        if prompts.is_empty() {
            self.classifier_prompts.remove(source);
        }
        target
    }

    fn classifier_notice(&mut self, row: &serde_json::Value, version: u32) -> Vec<Derived> {
        let Some(target) = self.classifier_target(row, version) else {
            return Vec::new();
        };
        if version < crate::services::tui_o::shadow::SAFETY_CLASSIFIER_VERSION {
            return Vec::new();
        }
        if !self.classifier_prompts.contains_key(&self.source)
            && let (Some(summary), Some(source)) = (&mut self.summary, &self.source)
        {
            summary.physical_end(&source.path);
        }
        let notice = if version < SAFETY_REFUSAL_VERSION {
            "Claude의 응답이 안전 분류기에 의해 중단되었습니다."
        } else if version < crate::services::tui_o::shadow::SAFETY_REQUEST_VERSION {
            "안전 검토로 답변이 멈췄어요. 이 글은 다음 요청에 포함되지 않으니 표현을 바꿔 다시 보내 주세요."
        } else {
            "안전 검토로 답변이 멈췄어요. 이 글은 다음 요청에 포함되지 않으니 요청 내용을 고쳐서 다시 보내 주세요."
        };
        let mut items = self.unit(
            self.unit_key(format!("{target}#safety_classifier"), UnitKind::Body),
            UnitContent::Payload(notice.into()),
            None,
            None,
            UnitProjection::Record(version),
            None,
        );
        for item in &mut items {
            if let Derived::Piece(p) = item {
                p.summary = Some(crate::services::turn_summary_line::Outcome::Failed);
            }
        }
        items
    }

    pub fn knows(&self, native_key: &str, kind: UnitKind) -> bool {
        self.seals.knows(&self.unit_key(native_key.into(), kind))
    }

    pub fn sealed(&self, native_key: &str, kind: UnitKind) -> bool {
        self.seals
            .is_sealed(&self.unit_key(native_key.into(), kind))
    }

    pub fn has_unsealed(&self) -> bool {
        !self.seals.unsealed().is_empty()
    }

    pub(super) fn tool_card_debt(&self) -> usize {
        self.cards.as_ref().map_or(0, ToolCardRun::projection_debt)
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
        !self.has_unsealed() && self.tool_card_debt() == 0 && !self.needs_rows_of(source)
    }

    pub(super) fn needs_rows_of(&self, source: &SourceId) -> bool {
        self.seals.unsealed_from(source)
            || self
                .upload_reads
                .values()
                .any(|(origin, _)| origin.as_ref() == Some(source))
            || self
                .summary
                .as_ref()
                .is_some_and(|run| run.needs_source_history(&source.path))
            || self.classifier_prompts.contains_key(&Some(source.clone()))
            || self.restart.needs_source_history(source)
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
        images: Option<Vec<ImageBody>>,
    ) -> Vec<Derived> {
        let identity_version = match projection {
            UnitProjection::Record(version)
            | UnitProjection::Final(version, _)
            | UnitProjection::PhysicalEnd(version) => version,
        };
        let normal = !matches!(projection, UnitProjection::PhysicalEnd(_))
            && !matches!(content, UnitContent::PayloadIfStarted(_));
        if self.cards.is_some()
            && unit_key.kind == UnitKind::Tool
            && unit_key.native_key.contains('#')
        {
            return vec![Derived::Blocked {
                reason: "native tool key contains reserved card separator".into(),
            }];
        }
        let planned =
            match plan_with_version(&content, identity_version.min(THINKING_LABEL_VERSION)) {
                Ok(planned) => planned,
                Err(reason) => return vec![Derived::Blocked { reason }],
            };
        match self.seals.seal(&unit_key, &planned) {
            SealOutcome::First => {}
            SealOutcome::Repeat => return Vec::new(),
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
        if unit_key.kind == UnitKind::Tool {
            if let (Some(cards), Some(meta)) = (&mut self.cards, meta) {
                if let Some(text) = meta.repl_summary.as_ref().or(meta.summary.as_ref()) {
                    self.image_summaries.insert(meta.id.clone(), text.clone());
                }
                out.extend(cards.tool(unit_key, meta));
                return out;
            }
            let reason = TOOL_CALL_PANEL.into();
            out.push(Derived::Excluded { unit_key, reason });
            return out;
        }
        if unit_key.kind == UnitKind::ToolResult {
            let reason = TOOL_RESULT_INTERNAL.into();
            let id = unit_key.native_key.clone();
            let summary = self.image_summaries.remove(&id);
            out.extend(
                images
                    .into_iter()
                    .flatten()
                    .filter_map(|body| image_work(&unit_key, body, summary.as_deref())),
            );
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
            (_, _, UnitContent::PayloadIfStarted(_))
                if !self.started_bodies.contains(&unit_key) =>
            {
                Some("pre_v14_codex_async_message")
            }
            (_, _, UnitContent::Thinking(_))
                if !self.started_bodies.contains(&unit_key)
                    && self.thinking.as_ref().is_some_and(|enabled| !enabled()) =>
            {
                Some(THINKING_OFF)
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
        let answer = match (&content, projection) {
            (UnitContent::Payload(text), UnitProjection::Final(version, end_ms))
                if text.contains(['|', '[']) && text.encode_utf16().count() <= 4000 =>
            {
                let start_ms = self
                    .summary
                    .as_ref()
                    .and_then(|run| run.info()?.started)
                    .map(|at| at.timestamp_millis());
                Some(Arc::new(FinalAnswer {
                    turn: start_ms.zip(end_ms),
                    raw: text.clone(),
                    count: pieces.len(),
                    display: Default::default(),
                    version,
                }))
            }
            _ => None,
        };
        if normal && let Some(run) = &mut self.summary {
            run.body(&unit_key, &content, pieces.len());
        }
        let piece = |(index, (payload, _))| {
            Derived::Piece(PieceWork {
                tool_card_members: Vec::new(),
                unit_key: unit_key.clone(),
                index: u32::try_from(index).unwrap_or(u32::MAX),
                payload,
                summary: None,
                notice_origin: None,
                reply: match &content {
                    UnitContent::Thinking(_) => {
                        Some(ReplyRef::Thinking(None, labelled && index == 0))
                    }
                    UnitContent::Progress(_) => Some(ReplyRef::Progress(None)),
                    _ => answer.clone().map(|a| ReplyRef::Answer(None, a)),
                },
            })
        };
        out.extend(pieces.into_iter().enumerate().map(piece));
        out
    }
}

fn bind_replies(items: &mut [Derived], source: &SourceId, range: std::ops::Range<u64>) {
    for item in items {
        if let Derived::Piece(piece) | Derived::Image(piece, _) = item {
            let coord = Coord {
                source: source.clone(),
                range: range.clone(),
            };
            match &mut piece.reply {
                Some(
                    ReplyRef::Thinking(at, _) | ReplyRef::Progress(at) | ReplyRef::Answer(at, _),
                ) => *at = Some(coord),
                reply => *reply = Some(ReplyRef::At(coord)),
            }
        }
    }
}

fn without_uploads(bodies: Vec<ImageBody>, uploads: Option<ShownUploads>) -> Vec<ImageBody> {
    match uploads {
        Some(ShownUploads::Private | ShownUploads::All) => Vec::new(),
        Some(ShownUploads::Each(uploads)) if uploads.len() == bodies.len() => bodies
            .into_iter()
            .zip(uploads)
            .filter_map(|(body, upload)| (!upload).then_some(body))
            .collect(),
        _ => bodies,
    }
}

fn image_work(result: &UnitKey, body: ImageBody, summary: Option<&str>) -> Option<Derived> {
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
    let (filename, payload) = image_label(&media_type, &sha256, summary)?;
    let piece = PieceWork {
        tool_card_members: Vec::new(),
        unit_key: UnitKey {
            native_key: format!("image:{sha256}"),
            kind: UnitKind::ToolImage,
            ..result.clone()
        },
        index: 0,
        payload,
        summary: None,
        notice_origin: None,
        reply: None,
    };
    Some(Derived::Image(
        piece,
        Arc::new(ImageAttachment {
            sha256,
            bytes,
            filename,
        }),
    ))
}

fn code_mode_exec_failed(value: &serde_json::Value) -> Option<bool> {
    let output = value.pointer("/payload/output/0/text")?.as_str()?;
    (value.pointer("/payload/type")?.as_str()? == "custom_tool_call_output"
        && output.lines().next()? == "Script failed")
        .then_some(true)
}
