//! Logical turn identity parsing shared by the response delivery fence.

use chrono::TimeZone;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ResponseTurnCoordinates {
    pub(super) start_offset: Option<i64>,
    pub(super) end_offset: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TurnRelation {
    Same,
    Distinct,
    Unknown,
}

impl TurnRelation {
    pub(super) fn absorb(&mut self, next: Self) -> bool {
        match next {
            Self::Same => {
                *self = Self::Same;
                true
            }
            Self::Unknown if *self == Self::Distinct => {
                *self = Self::Unknown;
                false
            }
            _ => false,
        }
    }
}

impl ResponseTurnCoordinates {
    pub(super) fn try_new(
        start_offset: Option<u64>,
        end_offset: Option<u64>,
    ) -> Result<Self, String> {
        fn db_offset(value: Option<u64>, name: &str) -> Result<Option<i64>, String> {
            value
                .map(|offset| i64::try_from(offset).map_err(|_| format!("{name} exceeds BIGINT")))
                .transpose()
        }
        let mut coordinates = Self {
            start_offset: db_offset(start_offset, "turn_start_offset")?,
            end_offset: db_offset(end_offset, "turn_end_offset")?,
        };
        // Normal head rotation rewrites the JSONL into a smaller coordinate
        // space. A pre-rotation start must not survive as an ordinary numeric
        // coordinate: the new file can later grow back to that same number and
        // make a distinct turn look identical. Keep only the post-rotation end,
        // which cannot collide with a later range that starts above it.
        if matches!(
            (coordinates.start_offset, coordinates.end_offset),
            (Some(start), Some(end)) if end < start
        ) {
            coordinates.start_offset = None;
        }
        Ok(coordinates)
    }

    pub(super) fn relation(self, persisted: Self) -> TurnRelation {
        match (self.start_offset, persisted.start_offset) {
            (Some(incoming), Some(current)) => {
                return if incoming == current {
                    TurnRelation::Same
                } else {
                    TurnRelation::Distinct
                };
            }
            _ => {}
        }
        match (self.end_offset, persisted.end_offset) {
            (Some(incoming), Some(current)) if incoming == current => TurnRelation::Same,
            (Some(_), Some(_)) => TurnRelation::Distinct,
            _ => TurnRelation::Unknown,
        }
    }
}

pub(super) fn parse_turn_started_at(
    value: Option<&str>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(value) {
        return Ok(Some(parsed.with_timezone(&chrono::Utc)));
    }
    let naive = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
        .map_err(|error| format!("parse task response turn start timestamp: {error}"))?;
    chrono::Local
        .from_local_datetime(&naive)
        .single()
        .map(|parsed| Some(parsed.with_timezone(&chrono::Utc)))
        .ok_or_else(|| "task response turn start timestamp is ambiguous in local time".to_string())
}
