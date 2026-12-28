use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState,
};
use tokio::sync::watch;

pub static CHOICE_WINDOWS: LazyLock<watch::Sender<HashMap<u64, Option<ChoiceWindow>>>> =
    LazyLock::new(Default::default);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceWindow {
    pub opened: uuid::Uuid,
    pub nonce: String,
    pub owner: HostedOwner,
    pub location: Option<HostedLocation>,
    pub record: Osc7501Record,
}

impl ChoiceWindow {
    pub fn belongs(&self, shared: &SharedData, provider: &ProviderKind) -> bool {
        self.owner.provider == provider.as_str()
            && self.owner.discord_token_hash == shared.token_hash
    }
}

pub(super) fn note(channel: u64, run: &HostReading) {
    if run.liveness == SessionLiveness::ProbeFailed {
        return;
    }
    let record = run
        .status
        .as_ref()
        .filter(|now| now.state == Osc7501State::Blocked);
    CHOICE_WINDOWS.send_if_modified(|windows| {
        let Some(record) = record else {
            return windows.insert(channel, None) != Some(None);
        };
        if let Some(Some(last)) = windows.get(&channel)
            && &last.record == record
            && last.nonce == run.nonce
            && last.owner == run.owner
        {
            return false;
        }
        let window = ChoiceWindow {
            opened: uuid::Uuid::new_v4(),
            nonce: run.nonce.clone(),
            owner: run.owner.clone(),
            location: run.location.clone(),
            record: record.clone(),
        };
        windows.insert(channel, Some(window));
        true
    });
}

pub(in crate::services::discord::turn_presence) fn forget(channel: u64, bot: &str, provider: &str) {
    CHOICE_WINDOWS.send_if_modified(|windows| {
        let known = windows.get(&channel).and_then(Option::as_ref);
        known.is_none_or(|window| {
            window.owner.discord_token_hash == bot && window.owner.provider == provider
        }) && windows.remove(&channel).is_some()
    });
}

pub async fn admitted_execution(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<HostedExecution> {
    let (run, _) = unbound::hosted_bound::read_view(shared, provider, channel).await?;
    (run.record.state == HostedState::Bound).then_some(*run.record)
}
