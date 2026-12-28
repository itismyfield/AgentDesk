use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState,
};
use crate::services::session_host::registry;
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

const TRUST_WAIT: &str = "폴더 신뢰 확인에서 멈췄어요.";
pub const TRUST: &str = "이 폴더를 신뢰할지 확인해 주세요.";

pub fn trust_window_text(owner: &HostedOwner, location: Option<&HostedLocation>) -> String {
    let safe = |value: &str| {
        (!value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
            && crate::utils::redact::redact_known_secrets(value) == value)
            .then(|| format!("`{value}`"))
    };
    let node = safe(&owner.owner_node).unwrap_or_else(|| "AgentDesk가 도는 컴퓨터".into());
    let session = safe(&owner.logical_key).unwrap_or_else(|| match owner.provider.as_str() {
        "claude" => "이 채널의 Claude".into(),
        _ => "이 채널의 agy".into(),
    });
    let open = location
        .and_then(|at| {
            let route = owner.channel_id.parse().ok().and_then(reattach_route)?;
            (at.execution_node == owner.owner_node
                && at.is_at(
                    route.endpoint.location_fields(),
                    &route.endpoint.session_name,
                ))
            .then_some(())?;
            if let Some(cmd) = registry::attach_command(at) {
                return Some(format!("같은 엔진 서버에 연결된 터미널에서 `{cmd}`로 열고"));
            }
            let engine = route.endpoint.host.label();
            let ids = registry::pane_ids(at)?
                .into_iter()
                .map(safe)
                .collect::<Option<Vec<_>>>()?;
            Some(format!(
                "같은 {engine} 서버의 터미널 목록에서 {}을 찾아 열고",
                ids.join(" / ")
            ))
        })
        .unwrap_or_else(|| "터미널 목록에서 열고".into());
    format!(
        "{TRUST_WAIT} {node}에서 {session} 세션을 {open} 창에 표시된 폴더를 본 뒤 직접 답해 주세요. {TRUST}"
    )
}

pub(crate) fn is_trust_window_text(text: &str) -> bool {
    text.starts_with(TRUST_WAIT) && text.ends_with(TRUST)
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
