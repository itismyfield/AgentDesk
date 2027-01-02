pub mod evidence;
pub mod matcher;

use std::collections::BTreeMap;
use std::future::Future;

use tokio::time::Instant;

use crate::services::tui_o::payload::{echo_text, payload_sha256};
use crate::services::tui_o::store::agy_delivery::HistoryFloor;
use crate::services::tui_o::writer::confirm::{bounded, first_proof};
use evidence::{
    CompletedPass, EvidenceScope, FIRST_PASS_AFTER, NotFoundEvidence, PermissionProof, RunScope,
    SECOND_PASS_AFTER,
};
use matcher::{Attribution, AttributionSnapshot, ObservedMessage, match_observations};

pub(crate) const PAGE_LIMIT: u8 = 100;
pub(crate) const PAGES_PER_STEP: usize = 10;

pub trait ProbeRead {
    fn credentials(&self) -> String;
    fn recorded_floor(
        &self,
        _: u64,
        _: HistoryFloor,
    ) -> impl Future<Output = Result<Option<ObservedMessage>, String>> + Send {
        std::future::ready(Err("recorded history access unproven".into()))
    }
    fn message(
        &self,
        channel: u64,
        id: u64,
    ) -> impl Future<Output = Result<Option<ObservedMessage>, String>> + Send;
    fn history(
        &self,
        channel: u64,
        before: Option<u64>,
        limit: u8,
    ) -> impl Future<Output = Result<Vec<ObservedMessage>, String>> + Send;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Progress {
    Waiting { until: Instant },
    Partial,
    FirstPassDone { second_from: Instant },
    Present,
    Incomplete(String),
    Absent(Box<NotFoundEvidence>),
}

#[derive(Debug)]
pub(crate) struct PassCursor {
    number: u8,
    upper: Option<u64>,
    before: Option<u64>,
    started_at: Instant,
    proof: PermissionProof,
    proof_read: Option<ObservedMessage>,
    proof_listed: bool,
}

pub struct ProbeSession {
    pub(in crate::services::tui_o::repost) scope: EvidenceScope,
    proof_ids: Vec<u64>,
    recorded_floor: Option<HistoryFloor>,
    settled_at: Instant,
    cursor: Option<PassCursor>,
    first: Option<CompletedPass>,
    observed: BTreeMap<u64, ObservedMessage>,
    seen: Attribution,
}

impl ProbeSession {
    pub fn update_proof_ids(&mut self, ids: &[u64]) {
        if !ids.is_empty() && self.proof_ids != ids {
            self.proof_ids.clear();
            self.proof_ids.extend_from_slice(ids);
        }
    }

    pub fn new(scope: EvidenceScope, proof_ids: Vec<u64>, settled_at: Instant) -> Self {
        Self {
            scope,
            proof_ids,
            recorded_floor: None,
            settled_at,
            cursor: None,
            first: None,
            observed: BTreeMap::new(),
            seen: Attribution::default(),
        }
    }

    pub fn for_recorded_attempt(
        scope: EvidenceScope,
        settled_at: Instant,
        floor: Option<HistoryFloor>,
    ) -> Self {
        Self {
            recorded_floor: floor,
            ..Self::new(scope, Vec::new(), settled_at)
        }
    }

    pub fn attribution(&self) -> &Attribution {
        &self.seen
    }

    fn observe(&mut self, message: &ObservedMessage) {
        let Some(old) = self.observed.get(&message.id) else {
            self.observed.insert(message.id, message.clone());
            return;
        };
        let mut footers = old.footers.clone();
        footers.extend(
            message
                .footers
                .iter()
                .filter(|f| !old.footers.contains(f))
                .cloned(),
        );
        let exact = |read: &ObservedMessage| {
            payload_sha256(echo_text(&read.content)) == self.scope.echo_sha256
        };
        let content = if exact(old) && !exact(message) {
            old.content.clone()
        } else {
            message.content.clone()
        };
        let merged = ObservedMessage {
            content,
            footers,
            rich_embeds: old.rich_embeds.max(message.rich_embeds),
            nonce: message.nonce.clone().or_else(|| old.nonce.clone()),
            ..message.clone()
        };
        self.observed.insert(message.id, merged);
    }

    fn judge(&mut self, snapshot: &AttributionSnapshot) {
        let mut seen = Attribution::default();
        match_observations(&self.scope, snapshot, self.observed.values(), &mut seen);
        self.seen = seen;
    }

    pub async fn advance(
        &mut self,
        reader: &impl ProbeRead,
        run: &RunScope,
        snapshot: &AttributionSnapshot,
    ) -> Progress {
        if *run != self.scope.run || reader.credentials() != self.scope.run.credentials {
            self.cursor = None;
            self.first = None;
            return Progress::Incomplete("the run or credentials changed".into());
        }
        self.judge(snapshot);
        if let AttributionSnapshot::Unknown(reason) = snapshot {
            self.cursor = None;
            self.first = None;
            return Progress::Incomplete(format!("attribution unknown: {reason}"));
        }
        let cursor = match self.cursor.take() {
            Some(cursor) => cursor,
            None => match self.start(reader).await {
                Ok(cursor) => cursor,
                Err(progress) => return progress,
            },
        };
        self.scan(reader, snapshot, cursor).await
    }

    async fn start(&mut self, reader: &impl ProbeRead) -> Result<PassCursor, Progress> {
        let (number, due) = match &self.first {
            Some(first) => (2, first.completed_at() + SECOND_PASS_AFTER),
            None => (1, self.settled_at + FIRST_PASS_AFTER),
        };
        let started_at = Instant::now();
        if started_at < due {
            return Err(Progress::Waiting { until: due });
        }
        let (scope, channel) = (&self.scope, self.scope.key.unit().channel_id);
        let verify = |id, read| Some((PermissionProof::verify(scope, id, &read)?, read));
        let read = |id| reader.message(channel, id);
        let unproven = || Progress::Incomplete("read permission unproven".into());
        let (proof, proof_read) = if let Some(floor) = self.recorded_floor {
            let read = bounded(reader.recorded_floor(channel, floor))
                .await
                .map_err(Progress::Incomplete)?;
            let proof =
                PermissionProof::recorded(scope, floor, read.as_ref()).ok_or_else(unproven)?;
            (proof, read)
        } else {
            let (proof, read) = first_proof(&self.proof_ids, read, verify)
                .await
                .map_err(Progress::Incomplete)?
                .ok_or_else(unproven)?;
            (proof, Some(read))
        };
        Ok(PassCursor {
            number,
            upper: None,
            before: None,
            started_at,
            proof,
            proof_read,
            proof_listed: false,
        })
    }

    async fn scan(
        &mut self,
        reader: &impl ProbeRead,
        snapshot: &AttributionSnapshot,
        mut cursor: PassCursor,
    ) -> Progress {
        let channel = self.scope.key.unit().channel_id;
        let lower = self.scope.original_anchor;
        for _ in 0..PAGES_PER_STEP {
            let page = match bounded(reader.history(channel, cursor.before, PAGE_LIMIT)).await {
                Ok(page) => page,
                Err(error) => return Progress::Incomplete(error),
            };
            let outside = cursor
                .before
                .is_some_and(|before| page.iter().any(|message| message.id >= before));
            if outside || page.len() > usize::from(PAGE_LIMIT) {
                return Progress::Incomplete("a history page outside the cursor".into());
            }
            if cursor.before.is_none() {
                cursor.upper = page.iter().map(|message| message.id).max();
                if let Some(read) = &cursor.proof_read
                    && read.id > lower
                    && cursor.upper.is_some_and(|upper| read.id <= upper)
                {
                    self.observe(read);
                }
            }
            let upper = cursor.upper.unwrap_or(lower);
            cursor.proof_listed |= page
                .iter()
                .any(|m| m.channel_id == channel && Some(m.id) == cursor.proof.message_id());
            let in_range = page
                .iter()
                .filter(|message| message.id > lower && message.id <= upper);
            for message in in_range {
                self.observe(message);
            }
            self.judge(snapshot);
            let oldest = page.iter().map(|message| message.id).min();
            if page.len() < usize::from(PAGE_LIMIT) || oldest.is_some_and(|id| id <= lower) {
                return self.complete(cursor);
            }
            cursor.before = oldest;
            tokio::task::yield_now().await;
        }
        self.cursor = Some(cursor);
        Progress::Partial
    }

    fn complete(&mut self, cursor: PassCursor) -> Progress {
        if let Some(proof) = cursor.proof.message_id()
            && proof > self.scope.original_anchor
            && (cursor.upper.is_none_or(|upper| proof > upper) || !cursor.proof_listed)
        {
            return Progress::Incomplete("history disagrees with the message read by id".into());
        }
        let pass = CompletedPass::new(
            self.scope.clone(),
            cursor.number,
            cursor.upper,
            cursor.started_at,
            cursor.proof,
        );
        if !self.seen.unreadable.is_empty() {
            self.first = None;
            return Progress::Incomplete("a re-post marker this build cannot read".into());
        }
        if !self.seen.is_clear() {
            self.first = None;
            return Progress::Present;
        }
        match self.first.take() {
            None => {
                let second_from = pass.completed_at() + SECOND_PASS_AFTER;
                self.first = Some(pass);
                Progress::FirstPassDone { second_from }
            }
            Some(first) => NotFoundEvidence::from_passes(self.settled_at, first, pass)
                .map(Box::new)
                .map_or_else(
                    || Progress::Incomplete("the passes do not pair".into()),
                    Progress::Absent,
                ),
        }
    }
}
