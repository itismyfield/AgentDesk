use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum UnmeasuredReason {
    MissingMeasurement,
    UntrustedWire,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "grade", content = "detail", rename_all = "snake_case")]
enum TailGrade {
    Unmeasured(UnmeasuredReason),
    #[cfg(test)]
    MeasuredEmpty,
    #[cfg(test)]
    MeasuredBacklog(std::num::NonZeroU64),
}

/// An observation carrier; only a future source-proof producer can grant a measured grade.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(in crate::services::discord) struct TailObservation {
    #[serde(flatten)]
    grade: TailGrade,
}

impl Default for TailObservation {
    fn default() -> Self {
        Self {
            grade: TailGrade::Unmeasured(UnmeasuredReason::MissingMeasurement),
        }
    }
}

impl TailObservation {
    pub(in crate::services::discord) fn is_unmeasured(&self) -> bool {
        matches!(self.grade, TailGrade::Unmeasured(_))
    }
}

impl<'de> Deserialize<'de> for TailObservation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Wire telemetry cannot restore process-local source proof or a consumption permit.
        serde::de::IgnoredAny::deserialize(deserializer)?;
        Ok(Self {
            grade: TailGrade::Unmeasured(UnmeasuredReason::UntrustedWire),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_wire_round_trip_cannot_restore_authority() {
        for observation in [
            TailObservation {
                grade: TailGrade::MeasuredEmpty,
            },
            TailObservation {
                grade: TailGrade::MeasuredBacklog(std::num::NonZeroU64::new(9).unwrap()),
            },
        ] {
            assert!(
                !observation.is_unmeasured(),
                "trusted control must be measured"
            );
            let wire = serde_json::to_vec(&observation).unwrap();
            let restored: TailObservation = serde_json::from_slice(&wire).unwrap();
            assert!(
                restored.is_unmeasured(),
                "wire cannot carry internal authority"
            );
        }
    }
}
