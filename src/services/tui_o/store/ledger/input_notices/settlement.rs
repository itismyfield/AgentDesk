//! Settled evidence keeps only its record digest and never withdraws a prepared send.
use super::super::LedgerState;
use super::super::exclusion_reason::{
    ExclusionReason, INPUT_NOTICE_LEGACY_IMPORTED, INPUT_NOTICE_SOURCE, OUTPUT_EXPIRED,
};
use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Settled {
    Policy {
        prompt_sha256: String,
    },
    Owned {
        origin: Box<NoticeOrigin>,
        native_key: String,
        prompt_sha256: String,
        owner: String,
    },
    Retention,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settlement {
    pub proof: Settled,
    pub expired_after: Option<u64>,
}

// This sufficient subset uses the neutral parser; other policy shapes keep normal admission.
pub(crate) fn policy_proven(prompt: &str) -> bool {
    use crate::services::tui_prompt_control as control;
    if control::classify_local_only_slash_control(prompt).is_some() {
        return true;
    }
    let clean = control::strip_terminal_controls(prompt);
    let mut text = control::strip_leading_injection_wrapper(clean.trim_start()).trim_start();
    if ["task-notification", "subagent_notification"]
        .iter()
        .any(|tag| {
            text.strip_prefix(&format!("<{tag}")).is_some_and(|tail| {
                tail.starts_with('>') || tail.chars().next().is_some_and(char::is_whitespace)
            })
        })
        || [
            "This session is being continued from a previous conversation",
            "Please continue the conversation from where we left it off",
        ]
        .iter()
        .any(|opening| text.starts_with(opening))
    {
        return true;
    }
    if let Some(tail) = text.strip_prefix("<local-command-caveat>")
        && let Some((_, rest)) = tail.split_once("</local-command-caveat>")
    {
        text = rest.trim_start();
    }
    text.starts_with("<command-name>")
        || text.starts_with("<command-message>")
        || text.starts_with("/loop ")
}

impl LedgerState {
    pub(crate) fn input_notice_settled(&self, key: &UnitKey) -> bool {
        self.latest_piece(key, 0).is_some_and(|(_, piece)| {
            use super::super::{LocalRetryMark, PieceOutcome};
            match piece.outcome {
                Some(
                    PieceOutcome::Posted(_)
                    | PieceOutcome::NotSent
                    | PieceOutcome::Ambiguous(_)
                    | PieceOutcome::Unresolved(_),
                ) => true,
                Some(PieceOutcome::NotFound) => {
                    piece.local_retry != Some(LocalRetryMark::Budget) || piece.outcome_at.is_none()
                }
                None | Some(PieceOutcome::Rejected(_)) => false,
            }
        }) || self.excluded(key).is_some()
    }
}

impl NoticeState {
    pub(crate) fn revision(&self, id: &RecordId) -> u64 {
        self.evidence.get(id).map_or(0, |e| {
            u64::from(e.has_prompt())
                | (u64::from(e.prompt_sha256.is_some()) << 1)
                | (u64::from(e.unit_key.is_some()) << 2)
                | (u64::from(e.has_payload()) << 3)
                | (u64::from(e.origin.is_some()) << 4)
                | (u64::from(self.unresolved.contains_key(id)) << 5)
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn terminal_for_test(
        &self,
        ledger: &LedgerState,
        id: &RecordId,
        evidence: &RetainedNoticeEvidence,
    ) -> bool {
        self.terminal(ledger, id, evidence)
    }

    pub(crate) fn terminal(
        &self,
        ledger: &LedgerState,
        id: &RecordId,
        evidence: &RetainedNoticeEvidence,
    ) -> bool {
        evidence.raw_record().is_none()
            || evidence
                .unit_key
                .as_ref()
                .is_some_and(|key| ledger.input_notice_settled(key))
            || (!self.settled.is_empty() && self.settled.contains_key(id))
    }

    pub(super) fn settle(
        &mut self,
        record: SourceRange,
        settlement: Settlement,
    ) -> Result<Option<UnitKey>, String> {
        let id = record_id(&record);
        let evidence = self
            .evidence
            .get(&id)
            .ok_or("settled notice has no evidence")?;
        if let Some(kept) = self.settled.get(&id) {
            if *kept != settlement {
                return Err("settled notice disposition changed".into());
            }
            return Ok(evidence.unit_key.clone());
        }
        let prompt = match settlement.proof {
            Settled::Retention => String::new(),
            _ => evidence.prompt()?.ok_or("settled notice has no prompt")?,
        };
        let digest = hex::encode(Sha256::digest(prompt.as_bytes()));
        match &settlement.proof {
            Settled::Retention => {
                if settlement.expired_after.is_some() {
                    return Err("retention settlement names a later binding".into());
                }
            }
            Settled::Policy { prompt_sha256 } => {
                if *prompt_sha256 != digest
                    || !policy_proven(&prompt)
                    || settlement.expired_after.is_some()
                {
                    return Err("settled notice policy is not a machine or local-only input".into());
                }
            }
            Settled::Owned {
                origin,
                native_key,
                prompt_sha256,
                owner,
            } => {
                if evidence.origin.as_deref() != Some(origin)
                    || origin.record != record
                    || evidence
                        .unit_key
                        .as_ref()
                        .is_none_or(|key| key.native_key != *native_key)
                    || *prompt_sha256 != digest
                    || owner.trim().is_empty()
                    || settlement
                        .expired_after
                        .is_some_and(|seq| seq <= origin.binding_seq)
                {
                    return Err("settled notice ownership proof changed its source or UUID".into());
                }
            }
        }
        let key = evidence.unit_key.clone();
        if let Some(evidence) = self.evidence.get_mut(&id) {
            evidence.release();
        }
        self.settled.insert(id, settlement);
        Ok(key)
    }
}

pub(crate) fn apply(
    ledger: &mut LedgerState,
    at: chrono::DateTime<chrono::Utc>,
    entry: NoticeEntry,
) {
    let started = matches!(entry, NoticeEntry::MigrationStarted { .. });
    let settlement = match &entry {
        NoticeEntry::Settled { settlement, .. } => Some(settlement.as_ref()),
        NoticeEntry::Materialized { evidence } => {
            let id = record_id(&evidence.record);
            ledger.input_notices.settled.get(&id)
        }
        _ => None,
    };
    let reason = match settlement.map(|settlement| &settlement.proof) {
        Some(Settled::Retention) => OUTPUT_EXPIRED,
        Some(_) => INPUT_NOTICE_SOURCE,
        None => INPUT_NOTICE_LEGACY_IMPORTED,
    };
    let settled_key = match &entry {
        NoticeEntry::Settled { record, .. } => ledger
            .input_notices
            .evidence
            .get(&record_id(record))
            .and_then(|e| e.unit_key.as_ref()),
        NoticeEntry::Materialized { evidence } if settlement.is_some() => {
            evidence.unit_key.as_ref()
        }
        _ => None,
    };
    if reason != OUTPUT_EXPIRED
        && settled_key.is_some_and(|key| ledger.latest_piece(key, 0).is_some())
    {
        ledger.violate("settled notice still has a prepared or posted send".into());
        return;
    }
    match ledger.input_notices.apply(entry) {
        Ok(Some(key)) => ledger.record_exclusion(key, ExclusionReason::from_static(reason)),
        Ok(None) => {}
        Err(reason) => ledger.violate(reason),
    }
    if started && ledger.input_notices.migration.is_some() {
        ledger.input_notices.frozen_at.get_or_insert(at);
    }
}
