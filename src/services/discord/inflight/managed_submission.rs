use super::*;

const MANAGED_SUBMISSION_PROTOCOL: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmissionPhase {
    /// The boundary is installed and no payload write was allowed yet.
    Waiting,
    /// The fence persisted before the first payload; resending is unsafe even if no key landed.
    MayHaveSubmitted,
    /// The exact birth proved that no key reached the pane; only a distinct birth may retry.
    NotSubmitted,
    /// A phase a newer binary wrote; kept verbatim and never read as `Waiting`.
    Unrecognized(String),
}

impl SubmissionPhase {
    fn as_str(&self) -> &str {
        match self {
            Self::Waiting => "waiting",
            Self::MayHaveSubmitted => "may_have_submitted",
            Self::NotSubmitted => "not_submitted",
            Self::Unrecognized(raw) => raw,
        }
    }
}

impl Serialize for SubmissionPhase {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SubmissionPhase {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.as_str() {
            "waiting" => Self::Waiting,
            "may_have_submitted" => Self::MayHaveSubmitted,
            "not_submitted" => Self::NotSubmitted,
            _ => Self::Unrecognized(raw),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedSubmissionRecord {
    pub(in crate::services::discord) protocol: u32,
    pub phase: SubmissionPhase,
}

impl ManagedSubmissionRecord {
    pub fn is_waiting(&self) -> bool {
        self.protocol == MANAGED_SUBMISSION_PROTOCOL && self.phase == SubmissionPhase::Waiting
    }

    /// Unknown protocols and phases rank above every known one so they are never lowered.
    fn rank(&self) -> u8 {
        match (self.protocol == MANAGED_SUBMISSION_PROTOCOL, &self.phase) {
            (true, SubmissionPhase::Waiting) => 1,
            (true, SubmissionPhase::MayHaveSubmitted) => 2,
            (true, SubmissionPhase::NotSubmitted) => 3,
            _ => u8::MAX,
        }
    }
}

fn same_birth_episode(a: &InflightTurnState, b: &InflightTurnState) -> bool {
    InflightEpisodePin::from_state(a).is_same_episode_as(&InflightEpisodePin::from_state(b))
}

/// Every row write keeps the stronger record of the same birth episode: a stale snapshot
/// cannot lower it and no write can promote an unmarked (LegacyUnknown) row.
pub(super) fn carry_forward(
    existing: Option<&InflightTurnState>,
    outgoing: &mut InflightTurnState,
) {
    let Some(existing) = existing.filter(|existing| same_birth_episode(existing, outgoing)) else {
        return;
    };
    let next = outgoing.managed_submission.take();
    outgoing.managed_submission = match (&existing.managed_submission, next) {
        (None, _) => None,
        (Some(durable), Some(next)) if next.rank() > durable.rank() => Some(next),
        (Some(durable), _) => Some(durable.clone()),
    };
}

impl InflightTurnState {
    pub(in crate::services::discord) fn has_native_herdr_input(&self) -> bool {
        matches!(&self.host_locator, Some(super::host_locator::PersistedHostLocator::Known(locator))
            if locator.host_kind == crate::services::session_host::HostKind::Herdr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(channel: u64) -> InflightTurnState {
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            channel,
            None,
            7,
            channel + 10,
            channel + 20,
            "legacy".into(),
            None,
            None,
            None,
            None,
            0,
        );
        state.turn_nonce = Some("original-nonce".into());
        state
    }

    fn record(phase: SubmissionPhase) -> ManagedSubmissionRecord {
        ManagedSubmissionRecord {
            protocol: MANAGED_SUBMISSION_PROTOCOL,
            phase,
        }
    }

    #[test]
    fn row_writes_never_lower_promote_or_transfer_the_submission_record() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let root = super::super::inflight_runtime_root().unwrap();
        let persist = |state: &InflightTurnState| {
            let path = inflight_state_path(&root, &ProviderKind::Claude, state.channel_id);
            let _lock = lock_inflight_state_path(&path).unwrap();
            super::super::store::persist_under_lock(&root, &path, state, "stale_writer").unwrap();
            super::super::load_inflight_state(&ProviderKind::Claude, state.channel_id)
                .unwrap()
                .managed_submission
        };

        let mut stale = row(6_803_001);
        let stronger = record(SubmissionPhase::MayHaveSubmitted);
        stale.managed_submission = Some(stronger.clone());
        super::super::save_inflight_state_create_new(&stale).unwrap();
        stale.managed_submission = Some(record(SubmissionPhase::Waiting));
        assert_eq!(persist(&stale), Some(stronger));

        let mut unmarked = row(6_803_002);
        super::super::save_inflight_state_create_new(&unmarked).unwrap();
        unmarked.managed_submission = Some(record(SubmissionPhase::Waiting));
        assert_eq!(persist(&unmarked), None);

        stale.turn_nonce = Some("successor-nonce".into());
        stale.managed_submission = None;
        assert_eq!(persist(&stale), None);
    }

    #[test]
    fn legacy_and_unmanaged_routes_stay_unknown() {
        let mut json = serde_json::to_value(row(6_804_001)).unwrap();
        assert!(json.get("managed_submission").is_none());
        let loaded: InflightTurnState = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(loaded.managed_submission, None);

        for (protocol, phase) in [(1, "observed"), (2, "waiting")] {
            json["managed_submission"] = serde_json::json!({"protocol": protocol, "phase": phase});
            let future: InflightTurnState = serde_json::from_value(json.clone()).unwrap();
            let durable = future.managed_submission.clone().unwrap();
            assert!(!durable.is_waiting());
            assert_eq!(
                serde_json::to_value(&future).unwrap()["managed_submission"],
                json["managed_submission"]
            );
            let mut stale = future.clone();
            stale.managed_submission = Some(record(SubmissionPhase::Waiting));
            carry_forward(Some(&future), &mut stale);
            assert_eq!(stale.managed_submission, Some(durable));
        }
    }
}
