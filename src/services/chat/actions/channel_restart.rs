#[cfg(unix)]
use std::sync::Arc;

use super::super::{Data, Error, SharedData};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
#[cfg(unix)]
use crate::services::chat::actions::restart_hosted;
#[cfg(unix)]
use crate::services::chat::queue::input_owner::restart_gate::Gate;
use crate::services::session_host::host_decision::{HostDecision, host_decision};
#[cfg(unix)]
use crate::services::session_host::terminal_switch::Switch;
#[cfg(all(any(test, feature = "test-support"), unix))]
use poise::serenity_prelude as serenity;

#[cfg(unix)]
const STOPS_ANSWER: &str = "진행 중인 답변은 여기서 멈춰요. 이미 나온 글은 남아요.";
#[cfg(unix)]
pub const TERMINAL_SWITCH_REFUSED: &str = "터미널 엔진을 바꾸지 않았어요.";

async fn restart_refusal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Option<String> {
    let Ok(_transition) = shared
        .session_transition_locks
        .lock(channel_id)
        .try_lock_owned()
    else {
        return Some("세션 전환 중이에요.".into());
    };
    let refusal = super::super::admin_host_guard::managed_reset_refusal;
    refusal(shared, provider, channel_id, true, true, None).await
}

pub async fn restart_channel<Say, SayFut>(
    data: &Data,
    channel_id: ChannelId,
    identity: (&str, &'static str, u64),
    say: Say,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
{
    let (user_name, command_name, operation_id) = identity;
    #[cfg(not(unix))]
    let _ = operation_id;
    log_command_received!(channel_id.get(), user_name, command_name);
    say("♻ 세션 다시 시작 중…".into()).await?;

    let (shared, provider) = (&data.shared, &data.provider);
    let pool = shared.pg_pool.as_ref();
    let token = Some(shared.token_hash.as_str());
    match host_decision(pool, token, Some(provider), channel_id.get()).await {
        HostDecision::Hold(reason) => {
            use super::channel_settings::notices::NO_HOST;
            return say(format!("♻ {NO_HOST} 다시 시작하지 않았어요. {reason}")).await;
        }
        #[cfg(unix)]
        HostDecision::Hosted { .. } => {
            return restart_hosted::run(
                shared.clone(),
                provider.clone(),
                channel_id,
                (&operation_id.to_string(), command_name, user_name),
                None,
                || say(STOPS_ANSWER.into()),
                &say,
            )
            .await;
        }
        #[cfg(not(unix))]
        HostDecision::Hosted { .. } => {}
        HostDecision::Unconfigured => {}
    }
    if let Some(reason) = restart_refusal(shared, provider, channel_id).await {
        return say(format!("♻ 세션을 다시 시작하지 않았어요. {reason}")).await;
    }
    Ok(())
}

#[cfg(unix)]
pub(super) async fn known_conversation(data: &Data, channel_id: ChannelId) -> Option<String> {
    let core = data.shared.core.lock().await;
    core.sessions
        .get(&channel_id)?
        .session_id
        .clone()
        .filter(|id| !id.trim().is_empty())
}

#[cfg(unix)]
pub(super) async fn keeps_old(data: &Data, channel: ChannelId) -> bool {
    use crate::services::chat::{agy_delivery::keeps_own_conversation, official_range};
    let known = restart_hosted::select(&data.shared, &data.provider, channel).await;
    let known = official_range::conversation(known, channel.get()).await;
    match (known, data.shared.pg_pool.as_ref()) {
        (Some(id), Some(pool)) => keeps_own_conversation(pool, &id).await,
        (id, _) => id.is_some(),
    }
}

#[cfg(unix)]
pub async fn switch_terminal<Say, SayFut>(
    data: &Data,
    channel_id: ChannelId,
    engine: &str,
    (id, requester): (&str, &str),
    say: Say,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
{
    let shared = &data.shared;
    use crate::services::hosted_launch::clear_epoch::snapshot;
    let epoch = snapshot(data.provider.as_str(), &shared.token_hash, channel_id.get());
    let waiting = match shared.hold_opening_switch(channel_id, id, &epoch).await {
        Ok(waiting) => waiting,
        Err(why) => return say(format!("{TERMINAL_SWITCH_REFUSED} {why}")).await,
    };
    let conversation = known_conversation(data, channel_id).await;
    let of = (shared.pg_pool.as_ref(), &data.provider, channel_id.get());
    use crate::services::session_host::{surface_policy::current_mode, terminal_choice::Mode};
    let agy_screen = data.provider == ProviderKind::Antigravity
        && (crate::services::chat::status::e2e_cells::E2eCells::is_configured_cell(
            channel_id.get(),
        ) || {
            let old = keeps_old(data, channel_id).await;
            current_mode(&data.provider, channel_id.get(), old) == Ok(Mode::Tui)
        });
    let switch = match Switch::admit(of, engine, conversation, agy_screen).await {
        Ok(switch) => switch,
        Err(why) => {
            drop(waiting);
            let why = crate::services::chat::prompt::text_trim::command_reason(why);
            return say(format!("{TERMINAL_SWITCH_REFUSED} {why}")).await;
        }
    };
    if waiting.is_some() && !epoch.unchanged() {
        drop(switch);
        drop(waiting);
        return say("세션 초기화로 전환 요청을 취소했어요.".into()).await;
    }
    let by = (id, "/terminal", requester);
    let gate = waiting.map_or_else(|| Gate::begin(shared, channel_id, false), Ok);
    run_switch(data, channel_id, (switch, gate), by, say).await
}

#[cfg(unix)]
pub(super) async fn run_switch<Say, SayFut>(
    data: &Data,
    channel_id: ChannelId,
    switch: restart_hosted::GuardedSwitch,
    by: (&str, &'static str, &str),
    say: Say,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
{
    let outcome = switch.0.outcome.clone();
    restart_hosted::run(
        Arc::clone(&data.shared),
        data.provider.clone(),
        channel_id,
        by,
        Some(switch),
        || say(STOPS_ANSWER.into()),
        &say,
    )
    .await?;
    match outcome.response().await {
        Some(response) => say(response).await,
        None => Ok(()),
    }
}

#[cfg(test)]
#[cfg(unix)]
mod host_guard_tests {
    use super::*;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::admin_host_guard::tests::live_core;
    use crate::services::chat::host_defer_gate::tests::{Case, map_channel, postgres};
    use crate::services::chat::host_teardown_fixture_test_host::shared_on;
    use crate::services::chat::host_teardown_gate::test_support::{
        busy_turn, channel_key, turn_kept,
    };

    #[tokio::test]
    async fn restart_keeps_the_turn_and_process_of_a_refused_session_pg() {
        let (db, pool) = postgres().await;
        let shared = shared_on(&pool).await;
        let provider = ProviderKind::Claude;
        use crate::services::chat::host_teardown_gate::test_support::Stored;
        use crate::services::hosted_admission::{Admission, force_for_test};
        let channel = ChannelId::new(1_479_671_303_173_000_000);
        let name = provider.build_tmux_session_name("p9b1-restart");
        map_channel(&shared, channel, "p9b1-restart").await;
        Case::Stored(Stored::Hosted)
            .seed(&pool, &channel_key(&shared, &name), &name, channel.get())
            .await;
        let token = busy_turn(&shared, channel, &name).await;
        let core = live_core(&pool, channel).await;
        let configured = [(channel.get(), "test-node")];
        let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &configured);
        let _off = force_for_test(Admission::new(false, None));
        let reason = restart_refusal(&shared, &provider, channel)
            .await
            .expect("a configured channel refuses the restart");
        assert!(
            turn_kept(&shared, channel, &token).await,
            "configured: turn kept"
        );
        assert!(core.untouched(), "configured: execution kept");
        assert!(
            reason.contains("이름이 지정된 세션은 초기화할 수 없어요"),
            "{reason}"
        );
        db.drop().await;
    }
}

#[cfg(all(test, unix))]
#[path = "../../discord/commands/restart/host_hold_tests.rs"]
mod host_hold_tests;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub async fn restart_channel_for_tests(
    http: &Arc<serenity::Http>,
    data: &Data,
    channel: ChannelId,
    identity: (&str, &'static str, u64),
) -> Result<Vec<String>, Error> {
    let quiet: SayProbe = Arc::new(|_| Box::pin(async {}));
    restart_channel_probed_for_tests(http, data, channel, identity, quiet).await
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub async fn switch_terminal_for_tests(
    data: &Data,
    channel: ChannelId,
    engine: &str,
    id: &str,
) -> Result<Vec<String>, Error> {
    let replies = std::sync::Mutex::new(Vec::new());
    let say = |text: String| {
        replies.lock().unwrap().push(text);
        async { Ok(()) }
    };
    switch_terminal(data, channel, engine, (id, "terminal-fixture"), say).await?;
    Ok(replies.into_inner().unwrap())
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub async fn switch_mode_for_tests(
    data: &Data,
    channel: ChannelId,
    id: &str,
    open: crate::services::session_host::terminal_switch::Opener,
) -> Result<Vec<String>, Error> {
    use crate::services::session_host::terminal_choice::Mode;
    let shared = &data.shared;
    let gate = match shared.begin_mode_switch(channel, id, None).await {
        Ok((gate, _)) => gate,
        Err(reply) => return Ok(vec![reply]),
    };
    let conversation = known_conversation(data, channel).await;
    let at = (shared.pg_pool.as_ref(), &data.provider, channel.get());
    let switch = Switch::admit_mode(at, (Mode::Stream, false), conversation, open).await?;
    let replies = std::sync::Mutex::new(Vec::new());
    let say = |text: String| {
        replies.lock().unwrap().push(text);
        async { Ok(()) }
    };
    let by = (id, "/tuimode", "mode-fixture");
    run_switch(data, channel, (switch, Ok(gate)), by, say).await?;
    Ok(replies.into_inner().unwrap())
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub type SayProbe = Arc<dyn Fn(String) -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub async fn restart_channel_probed_for_tests(
    _http: &Arc<serenity::Http>,
    data: &Data,
    channel: ChannelId,
    identity: (&str, &'static str, u64),
    probe: SayProbe,
) -> Result<Vec<String>, Error> {
    let replies = Arc::new(std::sync::Mutex::new(Vec::new()));
    let written = replies.clone();
    let say = move |text: String| {
        let (written, probe) = (written.clone(), probe.clone());
        async move {
            probe(text.clone()).await;
            written.lock().unwrap().push(text);
            Ok::<(), Error>(())
        }
    };
    restart_channel(data, channel, identity, say).await?;
    let replies = replies.lock().unwrap().clone();
    Ok(replies)
}
