use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState,
};
use crate::services::session_host::registry;
use adk_runtime::services::agent_protocol::choice::ChoiceRequest;
use tokio::sync::watch;

pub static CHOICE_WINDOWS: LazyLock<watch::Sender<HashMap<u64, Option<ChoiceWindow>>>> =
    LazyLock::new(Default::default);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowQuestion {
    pub request: (u64, String, ChoiceRequest),
    pub by_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceWindow {
    pub first_screen: bool,
    pub opened: uuid::Uuid,
    pub nonce: String,
    pub owner: HostedOwner,
    pub location: Option<HostedLocation>,
    pub record: Option<Osc7501Record>,
    pub question: Option<WindowQuestion>,
}

impl ChoiceWindow {
    pub fn folder_trust(&self) -> bool {
        self.record.as_ref().is_some_and(|r| {
            r.kind == Some(BlockedKind::Permission)
                && (r.status_id.as_deref() == Some("startup/trust")
                    || self.owner.provider == "claude"
                        && r.status_id.is_none()
                        && r.says("trust this folder"))
        })
    }

    pub fn answers_by_text(&self) -> bool {
        self.question.as_ref().is_some_and(|q| q.by_text)
    }

    pub fn current_question(&self, channel: u64) -> Option<bool> {
        let watch = lock(&WATCHES).get(&channel)?.clone();
        let watch = lock(&watch);
        let facts = watch.facts()?;
        let pending = question(facts, self.record.as_ref()?);
        Some(pending == self.question && facts.caught_up().ok()?)
    }

    pub fn belongs(&self, shared: &SharedData, provider: &ProviderKind) -> bool {
        self.owner.provider == provider.as_str()
            && self.owner.discord_token_hash == shared.token_hash
    }
}

const TRUST_WAIT: &str = "폴더 신뢰 확인에서 멈췄어요.";
pub const TRUST: &str = "이 폴더를 신뢰할지 직접 결정해 주세요.";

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
    let node = safe(&owner.owner_node).unwrap_or_else(|| "작업 중인 컴퓨터".into());
    let session = safe(&owner.logical_key).unwrap_or_else(|| "이 채널의 작업".into());
    let open = location
        .and_then(|at| {
            let route = reattach_route_for(owner.channel_id.parse().ok()?, &owner.provider)?;
            (at.execution_node == owner.owner_node
                && at.is_at(
                    route.endpoint.location_fields(),
                    &route.endpoint.session_name,
                ))
            .then_some(())?;
            if let Some(cmd) = registry::attach_command(at) {
                return Some(format!("터미널에서 `{cmd}`로 열고"));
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
        "{TRUST_WAIT} {node}에서 {session} 창을 {open} 창에 표시된 폴더를 본 뒤 직접 답해 주세요. {TRUST}"
    )
}

pub(crate) fn is_trust_window_text(text: &str) -> bool {
    text.starts_with(TRUST_WAIT)
        && (text.ends_with(TRUST) || text.ends_with("이 폴더를 신뢰할지 확인해 주세요."))
}

fn question(facts: &InputFacts, status: &Osc7501Record) -> Option<WindowQuestion> {
    use Osc7501State::*;
    let (id, asynchronous, ask) = facts.question_pending.as_ref()?;
    match (*asynchronous, status.state, status.kind) {
        (true, Working | Done | Idle, _) | (false, Blocked, Some(BlockedKind::Question)) => {
            Some(WindowQuestion {
                request: (0, id.clone(), ask.clone()?),
                by_text: *asynchronous,
            })
        }
        _ => None,
    }
}

pub(super) fn clear(channel: u64) {
    CHOICE_WINDOWS.send_if_modified(|windows| windows.insert(channel, None) != Some(None));
}

pub(super) fn starting(channel: u64, run: &HostReading) {
    show(
        channel,
        &run.owner,
        &run.location,
        &run.nonce,
        true,
        None,
        None,
    );
}

pub(super) fn note(channel: u64, run: &HostReading, facts: Option<&InputFacts>) {
    if run.liveness == SessionLiveness::ProbeFailed {
        return;
    }
    let ready = || question(facts?, run.status.as_ref()?);
    let question = ready().filter(|_| run.owner.provider == "codex");
    observe(
        channel,
        &run.owner,
        &run.location,
        &run.nonce,
        run.first_screen,
        run.status.as_ref(),
        question,
    );
}

pub(in crate::services::chat) fn observe(
    channel: u64,
    owner: &HostedOwner,
    location: &Option<HostedLocation>,
    nonce: &str,
    first_screen: bool,
    status: Option<&Osc7501Record>,
    question: Option<WindowQuestion>,
) {
    let active = |r: &&Osc7501Record| r.state == Osc7501State::Blocked || question.is_some();
    let Some(record) = status.filter(active) else {
        clear(channel);
        return;
    };
    show(
        channel,
        owner,
        location,
        nonce,
        first_screen,
        Some(record),
        question,
    );
}

fn show(
    channel: u64,
    owner: &HostedOwner,
    location: &Option<HostedLocation>,
    nonce: &str,
    first_screen: bool,
    record: Option<&Osc7501Record>,
    question: Option<WindowQuestion>,
) {
    CHOICE_WINDOWS.send_if_modified(|windows| {
        if let Some(Some(last)) = windows.get_mut(&channel)
            && last.first_screen == first_screen
            && last.nonce == nonce
            && last.owner == *owner
            && last.location == *location
            && last.question == question
            && (question.is_some()
                || (last.record.as_ref() == record
                    && last.record.as_ref().and_then(|r| r.window_stamp())
                        == record.and_then(|r| r.window_stamp())))
        {
            let changed = last.record.as_ref() != record;
            last.record = record.cloned();
            return changed;
        }
        let window = ChoiceWindow {
            first_screen,
            opened: uuid::Uuid::new_v4(),
            nonce: nonce.to_owned(),
            owner: owner.clone(),
            location: location.clone(),
            record: record.cloned(),
            question,
        };
        windows.insert(channel, Some(window));
        true
    });
}

pub(in crate::services::chat::watch) fn forget(channel: u64, bot: &str, provider: &str) {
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
    window: Option<&ChoiceWindow>,
) -> Option<HostedExecution> {
    if *provider != ProviderKind::Antigravity {
        let (run, _) = unbound::hosted_bound::read_view(shared, provider, channel).await?;
        let wanted = if window.is_some_and(|w| w.first_screen && w.folder_trust()) {
            HostedState::Pending
        } else {
            HostedState::Bound
        };
        return (run.record.state == wanted).then_some(*run.record);
    }
    channel_execution(
        shared.pg_pool.as_ref()?,
        &shared.token_hash,
        provider,
        channel,
    )
    .await
}

pub async fn channel_execution(
    pool: &sqlx::PgPool,
    bot: &str,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<HostedExecution> {
    use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord};
    use crate::services::chat::session_canonical_identity::lookup_hosted;
    let HostedLookup::Found(found) =
        lookup_hosted(pool, bot, provider.as_str(), &channel.to_string()).await
    else {
        return None;
    };
    let HostedRecord::Known(record) = found.record else {
        return None;
    };
    (record.state == HostedState::Bound
        && record.owner.owner_node == crate::config::session_hosts::local_node()?)
    .then_some(*record)
}
