use crate::services::discord::text_reply;
use std::sync::Arc;

use poise::serenity_prelude as serenity;

use crate::domain::provider::ProviderKind;
use crate::services::discord::admin_host_guard::ManagedReset;
use crate::services::session_host::host_decision::{HostDecision, host_decision};
#[cfg(unix)]
use crate::services::session_host::terminal_switch::Switch;

use super::super::{
    Context, Data, Error, SharedData, channel_runs_turn, check_auth, mailbox_cancel_active_turn,
};

#[cfg(unix)]
pub(super) mod hosted;

#[cfg(unix)]
pub(in crate::services::discord) use hosted::{SeedBlocked, seed_permit as hosted_seed_permit};

#[cfg(unix)]
use crate::services::discord::queue_io::input_owner::restart_seed::PROMPT as RESTART_SEED_PROMPT;
#[cfg(not(unix))]
const RESTART_SEED_PROMPT: &str = "안녕하세요. 세션 재시작 완료.";
const LOSES_TURN: &str = "⚠ 진행 중 턴 1회 손실 가능 — 안전하게 중단합니다.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RestartAction {
    NoActiveSession,
    ActiveSessionWithoutSessionId,
    ActiveSessionResumable { session_id: String },
}

pub(super) async fn resolve_restart_action(
    shared: &SharedData,
    channel_id: poise::serenity_prelude::ChannelId,
) -> RestartAction {
    let snapshot = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .map(|session| session.session_id.clone())
    };
    classify_restart_action(snapshot)
}

pub(super) fn classify_restart_action(session_snapshot: Option<Option<String>>) -> RestartAction {
    match session_snapshot {
        None => RestartAction::NoActiveSession,
        Some(None) => RestartAction::ActiveSessionWithoutSessionId,
        Some(Some(sid)) if sid.trim().is_empty() => RestartAction::ActiveSessionWithoutSessionId,
        Some(Some(sid)) => RestartAction::ActiveSessionResumable { session_id: sid },
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RestartSeedStatus {
    Started,
    Busy,
    Failed(String),
    RetryFailed(String),
}

fn restart_resume_note(provider: &ProviderKind, action: &RestartAction) -> String {
    match action {
        RestartAction::ActiveSessionResumable { session_id } if provider.supports_resume() => {
            format!("대화 컨텍스트는 session_id `{session_id}`에서 `--resume`으로 이어집니다.")
        }
        RestartAction::ActiveSessionResumable { .. } => {
            "이 provider는 resume을 지원하지 않아 신규 세션으로 시작합니다.".to_string()
        }
        RestartAction::ActiveSessionWithoutSessionId => {
            "기존 session_id가 없어 신규 세션으로 시작합니다.".to_string()
        }
        RestartAction::NoActiveSession => {
            "활성 세션이 없어 가능한 경우 새 세션으로 시작합니다.".to_string()
        }
    }
}

fn restart_seed_note(status: &RestartSeedStatus) -> String {
    match status {
        RestartSeedStatus::Started => "인사말 turn이 시작됐습니다.".to_string(),
        RestartSeedStatus::Busy => {
            "1회 재시도 후에도 Busy 상태라 인사말 turn은 시작하지 못했습니다.".to_string()
        }
        RestartSeedStatus::Failed(error) => {
            format!("인사말 turn 시작 실패: {error}")
        }
        RestartSeedStatus::RetryFailed(error) => {
            format!("인사말 turn 1회 재시도 후 실패: {error}")
        }
    }
}

fn build_restart_response(
    provider: &ProviderKind,
    action: &RestartAction,
    seed_status: &RestartSeedStatus,
) -> String {
    let header = format!("♻ 세션 재시작 요청 결과 (provider={}).", provider.as_str());
    let parts = [
        header,
        if *seed_status == RestartSeedStatus::Started {
            restart_resume_note(provider, action)
        } else {
            String::new()
        },
        restart_seed_note(seed_status),
    ];
    parts
        .iter()
        .filter(|line| !line.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

async fn start_restart_seed_turn(
    serenity_ctx: &serenity::Context,
    data: &Data,
    channel_id: serenity::ChannelId,
    command_name: &'static str,
) -> RestartSeedStatus {
    let channel_name_hint = {
        let core = data.shared.core.lock().await;
        core.sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.clone())
    };
    let metadata = serde_json::json!({
        "command": command_name,
        "provider": data.provider.as_str(),
    });

    retry_restart_seed(|| async {
        super::super::router::start_headless_turn(
            (serenity_ctx, &data.shared, &data.token),
            channel_id,
            RESTART_SEED_PROMPT,
            command_name,
            Some(command_name),
            Some(metadata.clone()),
            channel_name_hint.clone(),
        )
        .await
        .map(|_| ())
    })
    .await
}

async fn retry_restart_seed<Start, Fut>(mut start: Start) -> RestartSeedStatus
where
    Start: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), super::super::router::HeadlessTurnStartError>>,
{
    use super::super::router::HeadlessTurnStartError::{
        Conflict, Internal, InvalidTarget, SetupFailed,
    };
    const MAX_ATTEMPTS: usize = 2;
    const RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(1);

    for attempt in 0..MAX_ATTEMPTS {
        match start().await {
            Ok(_) => return RestartSeedStatus::Started,
            Err(Conflict(_) | SetupFailed(_)) if attempt + 1 < MAX_ATTEMPTS => {
                tokio::time::sleep(RETRY_DELAY).await;
            }
            Err(Conflict(_) | SetupFailed(_)) => {
                return RestartSeedStatus::Busy;
            }
            Err(Internal(error) | InvalidTarget(error)) => {
                return if attempt == 0 {
                    RestartSeedStatus::Failed(error)
                } else {
                    RestartSeedStatus::RetryFailed(error)
                };
            }
        }
    }

    RestartSeedStatus::Busy
}

async fn restart_managed_session<Warn, WarnFut>(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    command_name: &'static str,
    warn_in_flight: Warn,
) -> Result<Result<Option<String>, String>, Error>
where
    Warn: FnOnce() -> WarnFut,
    WarnFut: std::future::Future<Output = Result<(), Error>>,
{
    let Ok(transition) = shared
        .session_transition_locks
        .lock(channel_id)
        .try_lock_owned()
    else {
        return Ok(Err("세션 전환 중이라 초기화하지 않았어요".into()));
    };
    let refusal = super::super::admin_host_guard::managed_reset_refusal;
    if let Some(reason) = refusal(shared, provider, channel_id, true, true, None).await {
        return Ok(Err(reason));
    }
    let cancelled = if channel_runs_turn(shared, channel_id).await {
        warn_in_flight().await?;
        let cancel = mailbox_cancel_active_turn(shared, channel_id).await;
        if let Some(token) = &cancel.token {
            super::super::turn_stop::stop_active_turn(
                provider,
                token,
                crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSession,
                command_name,
            )
            .await;
        }
        cancel.token
    } else {
        None
    };

    let reset = super::control::reset_channel_provider_state(
        http,
        shared,
        provider,
        channel_id,
        !provider.supports_resume(),
        Some((&transition, cancelled.as_ref())),
    )
    .await;
    Ok(match reset {
        ManagedReset::Applied(tmux_name) => Ok(tmux_name),
        ManagedReset::Refused(reason) => Err(reason),
    })
}

async fn restart_channel<Say, SayFut, Seed, SeedFut>(
    http: &Arc<serenity::Http>,
    data: &Data,
    channel_id: serenity::ChannelId,
    identity: (&str, &'static str, u64),
    say: Say,
    start_seed: Seed,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
    Seed: FnOnce() -> SeedFut,
    SeedFut: std::future::Future<Output = RestartSeedStatus>,
{
    let (user_name, command_name, operation_id) = identity;
    #[cfg(not(unix))]
    let _ = operation_id;
    log_command_received!(channel_id.get(), user_name, command_name);
    say("♻ 세션 재시작 중...".into()).await?;

    let (shared, provider) = (&data.shared, &data.provider);
    let warn = || say(LOSES_TURN.into());
    let pool = shared.pg_pool.as_ref();
    let token = Some(shared.token_hash.as_str());
    match host_decision(pool, token, Some(provider), channel_id.get()).await {
        HostDecision::Hold(reason) => {
            return say(format!(
                "♻ 실행 호스트를 확인하지 못해 재시작하지 않았어요({reason})"
            ))
            .await;
        }
        #[cfg(unix)]
        HostDecision::Hosted { .. } => {
            return hosted::run(
                shared.clone(),
                provider.clone(),
                channel_id,
                (&operation_id.to_string(), command_name, user_name),
                None,
                warn,
                &say,
            )
            .await;
        }
        #[cfg(not(unix))]
        HostDecision::Hosted { .. } => {}
        HostDecision::Unconfigured => {}
    }
    let action = resolve_restart_action(shared, channel_id).await;
    let restarted = restart_managed_session(http, shared, provider, channel_id, command_name, warn);
    if let Err(reason) = restarted.await? {
        return say(format!("♻ 세션을 재시작하지 않았어요: {reason}")).await;
    }

    let seed_status = start_seed().await;
    say(build_restart_response(provider, &action, &seed_status)).await?;
    log_info_event!(
        "discord_restart_triggered",
        channel_id = channel_id.get(),
        user_name = %user_name,
        command = %command_name,
        provider = provider.as_str(),
        status = ?seed_status,
    );
    Ok(())
}

async fn run_restart(ctx: Context<'_>, command_name: &'static str) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }
    let say = |text: String| async move { text_reply::say(ctx, text).await.map_err(Error::from) };
    let serenity_ctx = ctx.serenity_context();
    restart_channel(
        &ctx.data().shared.provider_http(serenity_ctx),
        ctx.data(),
        ctx.channel_id(),
        (user_name, command_name, ctx.id()),
        say,
        || start_restart_seed_turn(serenity_ctx, ctx.data(), ctx.channel_id(), command_name),
    )
    .await
}

pub(super) async fn run_text_restart(
    ctx: &serenity::Context,
    msg: &serenity::Message,
    data: &Data,
    channel_id: serenity::ChannelId,
) -> Result<(), Error> {
    let say = |text: String| async move {
        crate::services::discord::http::send_channel_message_reply(&ctx.http, msg, text)
            .await
            .map(|_| ())
            .map_err(Error::from)
    };
    restart_channel(
        &ctx.http,
        data,
        channel_id,
        (&msg.author.name, "!restart", msg.id.get()),
        say,
        || start_restart_seed_turn(ctx, data, channel_id, "!restart"),
    )
    .await
}

/// Restart the current provider session immediately.
#[poise::command(slash_command, rename = "restart")]
pub(in crate::services::discord) async fn cmd_restart(ctx: Context<'_>) -> Result<(), Error> {
    run_restart(ctx, "/restart").await
}

use crate::domain::host_observation::hosted_kinds;

pub(in crate::services::discord) fn cmd_terminal() -> poise::Command<Data, Error> {
    let mut command = terminal();
    let labels: Vec<_> = hosted_kinds().map(|kind| kind.label()).collect();
    let names = labels.join(" / ");
    command.description = Some(format!("이 채널의 터미널 엔진({names})을 바꿉니다").into());
    let option = &mut command.parameters[0];
    option.description = Some(names.into());
    option.type_setter = Some(|o| o.kind(serenity::CommandOptionType::Integer));
    option.choices = labels
        .into_iter()
        .map(|name| poise::CommandParameterChoice {
            name: name.into(),
            localizations: Default::default(),
            __non_exhaustive: (),
        })
        .collect();
    command
}

#[poise::command(slash_command)]
async fn terminal(ctx: Context<'_>, engine: usize) -> Result<(), Error> {
    let kind = hosted_kinds().nth(engine).ok_or("unknown engine")?;
    let engine = kind.label();
    authorize_command!(ctx, "/terminal");
    ctx.defer().await?;
    let say = |text: String| async move { text_reply::say(ctx, text).await.map_err(Error::from) };
    #[cfg(unix)]
    let by = (&*ctx.id().to_string(), ctx.author().name.as_str());
    #[cfg(unix)]
    let switched = switch_terminal(ctx.data(), ctx.channel_id(), engine, by, say).await;
    #[cfg(not(unix))]
    let switched = say(format!("이 플랫폼에는 {engine}이(가) 없어요.")).await;
    switched
}

#[cfg(unix)]
pub(super) async fn known_conversation(
    data: &Data,
    channel_id: serenity::ChannelId,
) -> Option<String> {
    match resolve_restart_action(&data.shared, channel_id).await {
        RestartAction::ActiveSessionResumable { session_id } => Some(session_id),
        _ => None,
    }
}

#[cfg(unix)]
async fn switch_terminal<Say, SayFut>(
    data: &Data,
    channel_id: serenity::ChannelId,
    engine: &str,
    (id, requester): (&str, &str),
    say: Say,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
{
    let shared = &data.shared;
    let conversation = known_conversation(data, channel_id).await;
    let of = (shared.pg_pool.as_ref(), &data.provider, channel_id.get());
    let switch = match Switch::admit(of, engine, conversation).await {
        Ok(switch) => switch,
        Err(why) => return say(format!("터미널 엔진을 바꾸지 않았어요: {why}.")).await,
    };
    let by = (id, "/terminal", requester);
    run_switch(data, channel_id, switch, by, LOSES_TURN, say).await
}

#[cfg(unix)]
pub(super) async fn run_switch<Say, SayFut>(
    data: &Data,
    channel_id: serenity::ChannelId,
    switch: Switch,
    by: (&str, &'static str, &str),
    loses: &str,
    say: Say,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
{
    let outcome = switch.outcome.clone();
    hosted::run(
        Arc::clone(&data.shared),
        data.provider.clone(),
        channel_id,
        by,
        Some(switch),
        || say(loses.into()),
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
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::services::discord::admin_host_guard::tests::live_core;
    use crate::services::discord::host_defer_gate::tests::{
        Case, ScriptedTmux, map_channel, postgres,
    };
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::{
        busy_turn, channel_key, turn_kept,
    };

    #[tokio::test]
    async fn restart_keeps_the_turn_and_process_of_a_refused_session_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let tmux = ScriptedTmux::install();
        let (db, pool) = postgres().await;
        let shared = shared_on(&pool).await;
        let (provider, http) = (ProviderKind::Claude, Arc::new(serenity::Http::new("")));
        use crate::services::discord::host_teardown_gate::test_support::Stored;
        use crate::services::hosted_admission::{Admission, force_for_test};
        let channel = serenity::ChannelId::new(1_479_671_303_173_000_000);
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
        tmux.take_calls();
        let warned = AtomicBool::new(false);
        let warn = || {
            warned.store(true, Ordering::SeqCst);
            async { Ok(()) }
        };
        let restart = restart_managed_session(&http, &shared, &provider, channel, "/restart", warn);
        let restarted = restart.await.expect("restart");
        assert!(
            turn_kept(&shared, channel, &token).await,
            "configured: turn kept"
        );
        assert!(core.untouched(), "configured: execution kept");
        assert_eq!(
            tmux.take_calls(),
            Vec::<String>::new(),
            "configured: no tmux"
        );
        assert!(
            !warned.load(Ordering::SeqCst),
            "configured: no in-flight warning"
        );
        let reason = restarted.expect_err("a configured channel refuses the restart");
        assert!(
            reason.contains("no reset operation for a named session"),
            "{reason}"
        );
        db.drop().await;
    }
}

#[cfg(test)]
mod seed_tests;

#[cfg(all(test, unix))]
#[path = "restart/host_hold_tests.rs"]
mod host_hold_tests;

#[cfg(all(test, unix))]
pub(in crate::services::discord) use hosted::{
    probe_restart_seed_admitted_for_tests, probe_restart_seed_for_tests,
};

#[cfg(all(test, unix))]
pub(in crate::services::discord) async fn restart_channel_for_tests(
    http: &Arc<serenity::Http>,
    data: &Data,
    channel: serenity::ChannelId,
    identity: (&str, &'static str, u64),
) -> Result<Vec<String>, Error> {
    let quiet: SayProbe = Arc::new(|_| Box::pin(async {}));
    restart_channel_probed_for_tests(http, data, channel, identity, quiet).await
}

#[cfg(all(test, unix))]
pub(in crate::services::discord) async fn switch_terminal_for_tests(
    data: &Data,
    channel: serenity::ChannelId,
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

#[cfg(all(test, unix))]
pub(in crate::services::discord) async fn switch_mode_for_tests(
    data: &Data,
    channel: serenity::ChannelId,
    id: &str,
    open: crate::services::session_host::terminal_switch::Opener,
) -> Result<Vec<String>, Error> {
    use crate::services::session_host::terminal_choice::Mode;
    let shared = &data.shared;
    let conversation = known_conversation(data, channel).await;
    let at = (shared.pg_pool.as_ref(), &data.provider, channel.get());
    let switch = Switch::admit_mode(at, Mode::Stream, conversation, open).await?;
    let replies = std::sync::Mutex::new(Vec::new());
    let say = |text: String| {
        replies.lock().unwrap().push(text);
        async { Ok(()) }
    };
    let loses = super::tuimode::native::STOPS_ANSWER;
    let by = (id, "/tuimode", "mode-fixture");
    run_switch(data, channel, switch, by, loses, say).await?;
    Ok(replies.into_inner().unwrap())
}

#[cfg(all(test, unix))]
pub(in crate::services::discord) type SayProbe =
    Arc<dyn Fn(String) -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

#[cfg(all(test, unix))]
pub(in crate::services::discord) async fn restart_channel_probed_for_tests(
    http: &Arc<serenity::Http>,
    data: &Data,
    channel: serenity::ChannelId,
    identity: (&str, &'static str, u64),
    probe: SayProbe,
) -> Result<Vec<String>, Error> {
    async fn forbidden_seed() -> RestartSeedStatus {
        panic!("a Hosted restart must not invoke the legacy greeting seed");
    }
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
    restart_channel(http, data, channel, identity, say, forbidden_seed).await?;
    let replies = replies.lock().unwrap().clone();
    Ok(replies)
}
