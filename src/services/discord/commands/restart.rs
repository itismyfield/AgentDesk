use crate::domain::ids::ChannelId;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::outbound::bot_http::provider_http;
use crate::services::chat::outbound::channel::turn_io;
use poise::serenity_prelude as serenity;
#[cfg(all(any(test, feature = "test-support"), unix))]
use std::sync::Arc;

#[cfg(all(any(test, feature = "test-support"), unix))]
use crate::services::session_host::terminal_switch::Switch;

use super::super::{Data, Error, check_auth, formatting::Context};

#[path = "restart/channel.rs"]
mod channel;
#[cfg(unix)]
#[path = "../../chat/actions/restart_hosted.rs"]
pub mod hosted;
use channel::*;
#[cfg(unix)]
pub(super) use channel::{keeps_old, known_conversation, run_switch};

#[cfg(unix)]
pub(in crate::services::chat) use hosted::seed_permit as hosted_seed_permit;

#[cfg(unix)]
use crate::services::chat::queue::input_owner::restart_seed::PROMPT as RESTART_SEED_PROMPT;
#[cfg(not(unix))]
const RESTART_SEED_PROMPT: &str = "안녕하세요. 세션 재시작 완료.";

async fn start_restart_seed_turn(
    serenity_ctx: &serenity::Context,
    data: &Data,
    channel_id: ChannelId,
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
        super::super::input::start::start_headless_turn(
            (&turn_io(&serenity_ctx.http), &data.shared, &data.token),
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

#[doc = "현재 대화 세션을 다시 시작합니다"]
#[poise::command(slash_command, rename = "restart")]
pub(in crate::services::chat) async fn cmd_restart(ctx: Context<'_>) -> Result<(), Error> {
    let command_name = "/restart";
    let user_id = ids::user_id(ctx.author().id);
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }
    let say = |text: String| async move { text_reply::say(ctx, text).await.map_err(Error::from) };
    let serenity_ctx = ctx.serenity_context();
    restart_channel(
        &provider_http(&ctx.data().shared.http, serenity_ctx),
        ctx.data(),
        ids::channel_id(ctx.channel_id()),
        (user_name, command_name, ctx.id()),
        say,
        || {
            start_restart_seed_turn(
                serenity_ctx,
                ctx.data(),
                ids::channel_id(ctx.channel_id()),
                command_name,
            )
        },
    )
    .await
}

pub(super) async fn run_text_restart(
    ctx: &serenity::Context,
    msg: &serenity::Message,
    data: &Data,
    channel_id: ChannelId,
) -> Result<(), Error> {
    let say = |text: String| async move {
        crate::services::chat::http::send_channel_message_reply(&ctx.http, msg, text)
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

use crate::domain::host_observation::hosted_kinds;

pub(in crate::services::chat) fn cmd_terminal() -> poise::Command<Data, Error> {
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
    let engine = hosted_kinds()
        .nth(engine)
        .ok_or("선택한 터미널을 찾지 못했어요.")?;
    authorize_command!(ctx, "/terminal");
    ctx.defer().await?;
    let say = |text: String| async move { text_reply::say(ctx, text).await.map_err(Error::from) };
    choose_terminal(
        ctx.data(),
        ids::channel_id(ctx.channel_id()),
        engine.label(),
        (&ctx.id().to_string(), &ctx.author().name),
        say,
    )
    .await
}

pub(super) async fn run_text_terminal(
    ctx: &serenity::Context,
    msg: &serenity::Message,
    data: &Data,
    channel_id: ChannelId,
    engine: &str,
) -> Result<(), Error> {
    let say = |text: String| async move {
        crate::services::chat::http::send_channel_message_reply(&ctx.http, msg, text)
            .await
            .map(|_| ())
            .map_err(Error::from)
    };
    let by = (&*msg.id.get().to_string(), msg.author.name.as_str());
    choose_terminal(data, channel_id, engine, by, say).await
}

async fn choose_terminal<SayFut: Future<Output = Result<(), Error>>>(
    data: &Data,
    channel_id: ChannelId,
    engine: &str,
    by: (&str, &str),
    say: impl Fn(String) -> SayFut,
) -> Result<(), Error> {
    #[cfg(unix)]
    return switch_terminal(data, channel_id, engine, by, say).await;
    #[cfg(not(unix))]
    {
        let _ = (data, channel_id, by);
        say(format!("이 플랫폼에는 {engine}이(가) 없어요.")).await
    }
}

#[cfg(test)]
#[cfg(unix)]
#[path = "restart/host_guard_tests"]
mod host_guard_tests {
    use std::sync::atomic::{AtomicBool, Ordering};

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
        let (provider, http) = (ProviderKind::Claude, Arc::new(serenity::Http::new("")));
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
        assert!(
            !warned.load(Ordering::SeqCst),
            "configured: no in-flight warning"
        );
        let reason = restarted.expect_err("a configured channel refuses the restart");
        assert!(
            reason.contains("이름이 지정된 세션은 초기화할 수 없어요"),
            "{reason}"
        );
        db.drop().await;
    }
}

#[cfg(test)]
#[path = "restart/seed_tests.rs"]
mod seed_tests;

#[cfg(all(test, unix))]
#[path = "restart/host_hold_tests.rs"]
mod host_hold_tests;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use channel::{GREETING_STARTED, TERMINAL_SWITCH_REFUSED};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use hosted::{probe_restart_seed_admitted_for_tests, probe_restart_seed_for_tests};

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
    use crate::services::chat::queue::input_owner::restart_gate::Gate;
    let gate = match Gate::mode(shared, channel, id).await {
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
    let loses = super::tuimode::native::STOPS_ANSWER;
    let by = (id, "/tuimode", "mode-fixture");
    run_switch(data, channel, (switch, Ok(gate)), by, loses, say).await?;
    Ok(replies.into_inner().unwrap())
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub type SayProbe = Arc<dyn Fn(String) -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub async fn restart_channel_probed_for_tests(
    http: &Arc<serenity::Http>,
    data: &Data,
    channel: ChannelId,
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
