use crate::config::session_hosts::has_herdr_endpoint;
use crate::domain::provider::ProviderKind;
use crate::services::session_host::surface_policy::{Relation, relation};

pub(crate) const HERDR_NOT_ADMITTED: &str = "herdr launch is not admitted";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TmuxCreatePermit {
    channel: Option<u64>,
    provider: ProviderKind,
}

impl TmuxCreatePermit {
    pub fn standalone(channel: Option<u64>, provider: ProviderKind) -> Option<Self> {
        channel
            .is_none_or(|id| relation(id) == Relation::NotChild && !has_herdr_endpoint(id))
            .then_some(Self { channel, provider })
    }

    #[cfg(unix)]
    pub(crate) fn channel_for(&self, provider: ProviderKind) -> Result<Option<u64>, &'static str> {
        self.verify(self.channel, provider)?;
        Ok(self.channel)
    }

    pub fn verify(&self, channel: Option<u64>, provider: ProviderKind) -> Result<(), &'static str> {
        if self.channel == channel && self.provider == provider {
            Ok(())
        } else {
            Err(HERDR_NOT_ADMITTED)
        }
    }
}
