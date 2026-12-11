use sqlx::PgPool;

use super::HERDR_NOT_ADMITTED;
use crate::services::provider::ProviderKind;
use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
use crate::services::session_host::thread_launch::{ThreadLaunch, ThreadLaunchFacts};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TmuxCreatePermit {
    channel_id: Option<u64>,
    provider: ProviderKind,
}

impl TmuxCreatePermit {
    pub fn from_launch(
        channel_id: Option<u64>,
        provider: ProviderKind,
        launch: &ThreadLaunch,
    ) -> Result<Self, &'static str> {
        match launch {
            ThreadLaunch::Tmux => Ok(Self {
                channel_id,
                provider,
            }),
            ThreadLaunch::Herdr { .. } | ThreadLaunch::Hold(_) => Err(HERDR_NOT_ADMITTED),
        }
    }

    pub fn from_policy(
        channel_id: Option<u64>,
        provider: ProviderKind,
    ) -> Result<Self, &'static str> {
        let Some(channel) = channel_id else {
            return Ok(Self {
                channel_id: None,
                provider,
            });
        };
        match parent_policy(channel) {
            PolicyHost::Tmux => Ok(Self {
                channel_id: Some(channel),
                provider,
            }),
            PolicyHost::Herdr { .. } | PolicyHost::Unknown(_) => Err(HERDR_NOT_ADMITTED),
        }
    }

    pub async fn for_turn(
        pool: Option<&PgPool>,
        provider: &ProviderKind,
        channel_id: u64,
        session_key: Option<&str>,
    ) -> Option<Self> {
        let row = match parent_policy(channel_id) {
            PolicyHost::Herdr {
                via_parent: Some(_),
                ..
            } => crate::services::turn_host::read_row(pool, session_key).await,
            PolicyHost::Tmux
            | PolicyHost::Unknown(_)
            | PolicyHost::Herdr {
                via_parent: None, ..
            } => Ok(None),
        };
        let key = session_key.unwrap_or_default();
        let launch = ThreadLaunchFacts::from_observation(channel_id, key, &row).judge(provider);
        Self::from_launch(Some(channel_id), provider.clone(), &launch).ok()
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
