#[cfg(unix)]
use crate::config::session_hosts::has_herdr_endpoint;
use crate::domain::provider::ProviderKind;
#[cfg(unix)]
use crate::services::session_host::surface_policy::{Relation, relation};

pub(crate) const HERDR_NOT_ADMITTED: &str = "herdr launch is not admitted";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TmuxCreatePermit {
    channel: Option<u64>,
    provider: ProviderKind,
}

impl TmuxCreatePermit {
    pub(crate) fn issued(channel: Option<u64>, provider: ProviderKind) -> Self {
        Self { channel, provider }
    }

    #[cfg(unix)]
    pub(crate) fn standalone(channel: Option<u64>, provider: ProviderKind) -> Option<Self> {
        if let Some(id) = channel {
            if has_herdr_endpoint(id) {
                return None;
            }
            match relation(id) {
                Relation::NotChild => {}
                Relation::Child { parent } if !has_herdr_endpoint(parent) => {}
                Relation::Child { .. } | Relation::Unresolved => return None,
            }
        }
        Some(Self::issued(channel, provider))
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
