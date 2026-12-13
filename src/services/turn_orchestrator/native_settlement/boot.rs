use std::path::Path;

use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;

use super::{AttemptId, AttemptPhase, Budget, ChannelSettlement, StoreError, store};

#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct BootStamp {
    namespace: String,
    channel: u64,
    epoch: u64,
    revision: u64,
    digest: String,
}

pub enum BootActivation<'a> {
    NotCommitted,
    Unconfirmed,
    Committed(&'a BootStamp),
}

pub enum BootChannel {
    ImportPending,
    ImportBlocked,
    Prepared(PreparedBoot),
    Recover(RecoverableBoot),
}

pub struct PreparedBoot {
    root: OwnedRuntimeRoot,
    stamp: BootStamp,
    state: ChannelSettlement,
}

impl PreparedBoot {
    pub fn stamp(&self) -> &BootStamp {
        &self.stamp
    }

    pub fn state(&self) -> &ChannelSettlement {
        &self.state
    }
}

pub struct RecoverableBoot(PreparedBoot);

impl RecoverableBoot {
    pub fn state(&self) -> &ChannelSettlement {
        self.0.state()
    }

    pub fn exact_host_owner(
        &self,
        provider: &str,
        token_hash: &str,
        channel: &str,
        runtime: &Path,
    ) -> bool {
        let stamp = &self.0.stamp;
        stamp.namespace.split_once('/') == Some((provider, token_hash))
            && channel == stamp.channel.to_string()
            && self.0.root.covers(runtime)
    }

    pub fn exact_host_target(
        &self,
        attempt: &AttemptId,
        host: &str,
        owner: &str,
        endpoint: &str,
    ) -> bool {
        self.state()
            .attempt(attempt)
            .and_then(|saved| saved.attribution.as_ref())
            .is_some_and(|saved| {
                let target = &saved.key.attempt.target;
                target.host == host && target.owner == owner && target.root == endpoint
            })
    }

    pub fn exact_execution(
        &self,
        attempt: &AttemptId,
        episode: &crate::domain::human_input::native_source::Episode,
        execution_nonce: &str,
    ) -> bool {
        episode.generation != 0
            && !episode.turn_nonce.is_empty()
            && !execution_nonce.is_empty()
            && self
                .state()
                .attempt(attempt)
                .and_then(|saved| saved.attribution.as_ref())
                .is_some_and(|source| {
                    source.owning_episode.as_ref() == Some(episode)
                        && source.key.attempt.target.execution_nonce == execution_nonce
                })
    }
}

pub fn inspect_channel(
    root: &OwnedRuntimeRoot,
    runtime: &Path,
    namespace: &str,
    channel: u64,
    budget: Budget,
    activation: BootActivation<'_>,
) -> Result<BootChannel, StoreError> {
    if matches!(activation, BootActivation::Unconfirmed) {
        return Ok(BootChannel::ImportBlocked);
    }
    let Some((state, digest)) = store::inspect_boot(root, runtime, namespace, channel, budget)?
    else {
        return Ok(match activation {
            BootActivation::NotCommitted => BootChannel::ImportPending,
            _ => BootChannel::ImportBlocked,
        });
    };
    if state.committed.attempts.iter().any(|(id, input)| {
        matches!(input.phase, AttemptPhase::OutcomeCommitted { .. })
            && input
                .attribution
                .as_ref()
                .is_some_and(|source| source.owning_episode.is_some())
            && !state.committed.effects.contains_key(id)
    }) {
        return Ok(BootChannel::ImportBlocked);
    }
    if let Some(clear) = state.clear_fence()
        && let super::SelectorExpectation::Captured(value) = &clear.fence().selector
    {
        use crate::db::dispatched_sessions::rotation_selector::SelectorSnapshot;
        let Ok(selector) = serde_json::from_value::<SelectorSnapshot>(value.clone()) else {
            return Ok(BootChannel::ImportBlocked);
        };
        if !namespace
            .split_once('/')
            .is_some_and(|(provider, token)| selector.matches_scope(provider, token, channel))
        {
            return Ok(BootChannel::ImportBlocked);
        }
    }
    let stamp = BootStamp {
        namespace: namespace.into(),
        channel,
        epoch: state.epoch(),
        revision: state.revision(),
        digest,
    };
    let prepared = PreparedBoot {
        root: root.clone(),
        stamp,
        state,
    };
    Ok(match activation {
        BootActivation::NotCommitted => BootChannel::Prepared(prepared),
        BootActivation::Committed(expected) if *expected == prepared.stamp => {
            BootChannel::Recover(RecoverableBoot(prepared))
        }
        _ => BootChannel::ImportBlocked,
    })
}
