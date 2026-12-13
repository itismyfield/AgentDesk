use super::HERDR_NOT_ADMITTED;
use crate::services::provider::ProviderKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TmuxCreatePermit {
    channel_id: Option<u64>,
    provider: ProviderKind,
}

impl TmuxCreatePermit {
    pub(crate) fn granted(channel_id: Option<u64>, provider: ProviderKind) -> Self {
        Self {
            channel_id,
            provider,
        }
    }

    pub fn admits(&self, channel_id: Option<u64>, provider: &ProviderKind) -> bool {
        self.channel_id == channel_id && self.provider == *provider
    }

    pub fn verify(
        &self,
        channel_id: Option<u64>,
        provider: &ProviderKind,
    ) -> Result<(), &'static str> {
        self.admits(channel_id, provider)
            .then_some(())
            .ok_or(HERDR_NOT_ADMITTED)
    }
}
