use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedOwner};
use tokio::sync::watch;

pub static CHOICE_WINDOWS: LazyLock<watch::Sender<HashMap<u64, Option<ChoiceWindow>>>> =
    LazyLock::new(Default::default);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceWindow {
    pub opened: uuid::Uuid,
    pub nonce: String,
    pub owner: HostedOwner,
    pub record: Osc7501Record,
}

impl ChoiceWindow {
    pub fn belongs(&self, shared: &SharedData, provider: &ProviderKind) -> bool {
        self.owner.provider == provider.as_str()
            && self.owner.discord_token_hash == shared.token_hash
    }
}

pub(super) fn note(run: &HostedExecution, seen: &HostStatusObservation) {
    let Ok(channel) = run.owner.channel_id.parse::<u64>() else {
        return;
    };
    let record = match seen {
        HostStatusObservation::Unavailable(_) => return,
        HostStatusObservation::Reported(now) => Some(*now).filter(|now| {
            matches!(
                now.kind,
                Some(BlockedKind::Permission | BlockedKind::Question)
            )
        }),
        _ => None,
    };
    CHOICE_WINDOWS.send_if_modified(|windows| {
        let Some(record) = record else {
            return windows.insert(channel, None).flatten().is_some();
        };
        let same = |last: &ChoiceWindow| {
            last.record == record && last.nonce == run.execution_nonce && last.owner == run.owner
        };
        if windows
            .get(&channel)
            .and_then(Option::as_ref)
            .is_some_and(same)
        {
            return false;
        }
        let window = ChoiceWindow {
            opened: uuid::Uuid::new_v4(),
            nonce: run.execution_nonce.clone(),
            owner: run.owner.clone(),
            record,
        };
        windows.insert(channel, Some(window));
        true
    });
}

pub(super) fn forget(shared: &SharedData, provider: &ProviderKind, channel: ChannelId) {
    CHOICE_WINDOWS.send_if_modified(|windows| {
        let known = windows.get(&channel.get()).and_then(Option::as_ref);
        known.is_some_and(|window| window.belongs(shared, provider))
            && windows.remove(&channel.get()).is_some()
    });
}

pub async fn admitted_execution(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<HostedExecution> {
    let (run, _) = unbound::herdr_bound::read_admitted(shared, provider, channel).await?;
    Some(*run.record)
}
