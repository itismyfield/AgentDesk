//! Retain the native row before the spool can release it, including unresolved identity.

use super::*;
use crate::services::tui_o::shadow::{SourceId, SourceRange};
use crate::services::tui_o::store::ledger::input_notices::NoticeEvidence;
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};

impl Projection {
    pub(crate) fn project_record(
        &mut self,
        channel: u64,
        provider: ShadowProvider,
        source: &SourceId,
        record: &CapturedRecord,
        origin: Result<NoticeOrigin, String>,
    ) -> Result<Option<PieceWork>, String> {
        let projected = self.project(channel, provider, record, origin.clone());
        if matches!(projected, Ok(None)) || !self.enabled || provider != ShadowProvider::Claude {
            return projected;
        }
        let input = (serde_json::from_slice(&record.line).ok())
            .and_then(|value: serde_json::Value| native_input(&value));
        if let Some(input) = input {
            let range = SourceRange {
                source: source.clone(),
                start: record.start,
                end: record.end,
            };
            let origin = origin.ok().filter(|origin| {
                origin.record == range
                    && !origin.logical_session.trim().is_empty()
                    && origin.binding_seq != 0
                    && !origin.execution_nonce.trim().is_empty()
            });
            let payload = input.notice();
            let NativeInput { prompt, uuid, .. } = input;
            let key = uuid
                .filter(|uuid| !uuid.trim().is_empty())
                .map(|native_key| UnitKey {
                    channel_id: channel,
                    provider,
                    native_key,
                    kind: UnitKind::InputNotice,
                });
            self.pending.push(NoticeEvidence {
                record: range,
                raw_record: record.line.clone(),
                prompt_sha256: Some(hex::encode(Sha256::digest(prompt.as_bytes()))),
                prompt: Some(prompt),
                unit_key: key,
                payload,
                origin: origin.map(Box::new),
            });
        }
        projected
    }

    pub(crate) fn take_evidence(&mut self) -> Vec<NoticeEvidence> {
        std::mem::take(&mut self.pending)
    }
}

/// Below a frozen source's lower; on a source the freeze did not hold, a row written before the
/// freeze, or for a row without a time, one whose source the freeze had already bound.
pub(crate) fn before_migration_floor(
    state: &crate::services::tui_o::store::ledger::input_notices::NoticeState,
    record: &SourceRange,
    raw_record: &[u8],
    origin: Option<&NoticeOrigin>,
) -> bool {
    state.migration.as_ref().is_some_and(|snapshot| {
        match snapshot.sources.iter().find(|s| s.source == record.source) {
            Some(source) => record.start < source.lower,
            None => match written_at(raw_record) {
                Some(at) => state.frozen_at.is_some_and(|frozen| at < frozen),
                None => {
                    origin.is_some_and(|origin| origin.binding_seq <= snapshot.binding_checkpoint)
                }
            },
        }
    })
}

// An older binding alone does not date a row from a source absent at the freeze.
pub(crate) fn has_frozen_record_boundary(
    state: &crate::services::tui_o::store::ledger::input_notices::NoticeState,
    input: &NoticeEvidence,
) -> bool {
    state.migration.as_ref().is_some_and(|snapshot| {
        snapshot
            .sources
            .iter()
            .any(|source| source.source == input.record.source)
            || written_at(&input.raw_record).is_some()
    })
}

#[derive(serde::Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum TimestampKey {
    Timestamp,
    #[serde(other)]
    Other,
}

type WrittenAt = Option<chrono::DateTime<chrono::Utc>>;

enum TimestampScan {
    Row,
    Timestamp,
    Skip,
}

struct TimestampRow(WrittenAt);

impl<'de> serde::Deserialize<'de> for TimestampRow {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        input.deserialize_map(TimestampScan::Row).map(Self)
    }
}

impl<'de> DeserializeSeed<'de> for TimestampScan {
    type Value = WrittenAt;

    fn deserialize<D: serde::Deserializer<'de>>(self, input: D) -> Result<WrittenAt, D::Error> {
        input.deserialize_any(self)
    }
}

macro_rules! skip_timestamp_scalars {
    ($($visit:ident: $scalar:ty),*) => {
        $(fn $visit<E: serde::de::Error>(self, _: $scalar) -> Result<WrittenAt, E> {
            Ok(None)
        })*
    };
}

impl<'de> Visitor<'de> for TimestampScan {
    type Value = WrittenAt;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("native record JSON")
    }

    skip_timestamp_scalars!(visit_bool: bool, visit_i64: i64, visit_u64: u64, visit_f64: f64);

    fn visit_unit<E: serde::de::Error>(self) -> Result<WrittenAt, E> {
        Ok(None)
    }

    fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<WrittenAt, E> {
        Ok(match self {
            Self::Timestamp => chrono::DateTime::parse_from_rfc3339(text)
                .ok()
                .map(|at| at.to_utc()),
            _ => None,
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WrittenAt, A::Error> {
        while seq.next_element_seed(Self::Skip)?.is_some() {}
        Ok(None)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut row: A) -> Result<WrittenAt, A::Error> {
        let mut found = None;
        while let Some(key) = row.next_key()? {
            if matches!((&self, key), (Self::Row, TimestampKey::Timestamp)) {
                found = row.next_value_seed(Self::Timestamp)?;
            } else {
                row.next_value_seed(Self::Skip)?;
            }
        }
        Ok(found)
    }
}

pub(super) fn written_at(raw: &[u8]) -> WrittenAt {
    serde_json::from_slice::<TimestampRow>(raw).ok()?.0
}
