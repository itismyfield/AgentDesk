use super::super::{Data, Error, check_auth, formatting::Context};
pub use super::text_command_match::TuiMode;
use crate::domain::ids::{ChannelId, UserId};
#[cfg(unix)]
use crate::domain::provider::ProviderKind;
use crate::services::chat::actions::channel_settings::{
    SettingOutcome::{self, *},
    SettingResult, Target,
};
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
#[cfg(unix)]
use crate::services::chat::mailbox_probe::channel_runs_turn;
#[cfg(unix)]
use crate::services::chat::queue::input_owner::{ingress, restart_gate};
#[cfg(unix)]
use crate::services::chat::status::e2e_cells::E2eCells;
use crate::services::chat::{
    outbound::{bot_http::provider_http, channel::turn_io},
    shared_state::TurnIo,
};
use poise::serenity_prelude as serenity;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

#[cfg(unix)]
const NOT_READY: &str = "agy의 화면 모드는 아직 준비 중이에요. 지금 방식 그대로 써 주세요.";

#[cfg(unix)]
const STARTS_NEW: &str = "이 채널의 agy 대화는 예전 폴더에 있어 화면 모드로 이어 받을 수 없어요. `/tuimode on-new`로 켜면 개인 agy 목록에도 보이는 새 대화를 시작해요. 지금 대화를 이어 가려면 그대로 두세요.";

#[cfg(not(unix))]
const OFFICIAL_ONLY: &str = "Windows에서는 화면 모드를 쓸 수 없어요. 공식 통신 방식으로만 답해요.";

#[doc = "채널이 화면(on)으로 답할지 공식 통신 방식(off)으로 답할지 정합니다"]
#[poise::command(slash_command, rename = "tuimode")]
pub(in crate::services::chat) async fn cmd_tuimode(
    ctx: Context<'_>,
    #[description = "on / off / on-new(agy 새 대화) (비우면 지금 모드)"] mode: Option<TuiMode>,
) -> Result<(), Error> {
    let (user, data) = (ctx.author(), ctx.data());
    let author = ids::user_id(user.id);
    if !check_auth(author, &user.name, &data.shared, &data.token).await {
        return Ok(());
    }
    let channel = ids::channel_id(ctx.channel_id());
    log_command_received!(channel.get(), &user.name, "/tuimode");
    let say = |text: String| async move { text_reply::say(ctx, text).await.map_err(Error::from) };
    let io = turn_io(&provider_http(&data.shared.http, ctx.serenity_context()));
    let at = (&io, channel, (author, user.name.as_str()));
    let answered = answer(data, at, (ctx.id(), false), mode, ctx.defer(), say);
    answered.await.map(drop)
}

pub(super) async fn answer<F: Future<Output = Result<(), Error>>>(
    data: &Data,
    at: (&TurnIo, ChannelId, (UserId, &str)),
    (id, keep_running): (u64, bool),
    mode: Option<TuiMode>,
    defer: impl Future<Output = Result<(), serenity::Error>>,
    say: impl Fn(String) -> F,
) -> Result<Option<SettingOutcome>, Error> {
    let done = |outcome| move |()| Some(outcome);
    if mode.is_some() && !keep_running {
        newest().insert(at.1, id);
    }
    #[cfg(unix)]
    let gate = mode.map(|_| data.shared.begin_mode_switch(at.1, &id.to_string()));
    defer.await?;
    #[cfg(unix)]
    {
        use native::{Mode, admit, refusal, status};
        if let Err(why) = ingress::command_thread(at.0, at.1).await {
            tracing::warn!(channel_id = %at.1, %why, "tuimode thread lookup failed");
            let why = "스레드의 부모 채널을 확인하지 못했어요. 잠시 뒤 다시 시도해 주세요.";
            return say(why.into()).await.map(done(Refused));
        }
        let Some((mode, gate)) = mode.zip(gate) else {
            let agy = data.provider == ProviderKind::Antigravity;
            let old = agy && super::restart::keeps_old(data, at.1).await;
            let now = status(&data.provider, at.1.get(), old);
            return say(now).await.map(done(Unchanged));
        };
        let (wanted, old) = match refusal(data, at.1, mode).await {
            Ok(target) => target,
            Err(why) => return say(why).await.map(done(Refused)),
        };
        let (gate, operation) = match gate.await {
            Ok(admission) => admission,
            Err(response) => return say(response).await.map(done(Refused)),
        };
        if keep_running && channel_runs_turn(&data.shared, at.1).await {
            return Ok(None);
        }
        let switch = match admit(data, at, (wanted, old)).await {
            Ok(Some(switch)) => switch,
            Ok(None) => {
                let next = match wanted {
                    Mode::Tui => "화면 모드로",
                    Mode::Stream => "공식 통신 방식으로",
                };
                let response = format!("다음 글부터 {next} 답해요.");
                restart_gate::remember(&operation, response.clone());
                return say(response).await.map(done(Deferred));
            }
            Err(why) => {
                tracing::warn!(channel_id = %at.1, why, "tuimode refused");
                let same = native::runs_in(data, at.1, (wanted, old));
                let outcome = if same { Unchanged } else { Refused };
                return say(native::refused(why)).await.map(done(outcome));
            }
        };
        let id = id.to_string();
        let by = (id.as_str(), "/tuimode", at.2.1);
        super::restart::run_switch(data, at.1, (switch, Ok(gate)), by, say).await?;
        Ok(Some(match native::switch_mode(at.1.get()) {
            Some(_) => Deferred,
            None if native::runs_in(data, at.1, (wanted, old)) => Applied,
            None => Failed,
        }))
    }
    #[cfg(not(unix))]
    {
        let _ = (data, at, id, keep_running, mode);
        say(OFFICIAL_ONLY.into()).await.map(done(Refused))
    }
}

fn newest() -> std::sync::MutexGuard<'static, HashMap<ChannelId, u64>> {
    static NEWEST: LazyLock<Mutex<HashMap<ChannelId, u64>>> = LazyLock::new(Default::default);
    NEWEST.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn answer_api(
    data: &Data,
    io: &TurnIo,
    channel: ChannelId,
    (id, mode): (u64, Option<TuiMode>),
) -> Option<SettingResult> {
    let told = Mutex::new(String::new());
    let say = |text: String| {
        *told.lock().unwrap_or_else(PoisonError::into_inner) = text;
        std::future::ready(Ok(()))
    };
    let at = (io, channel, (UserId::new(1), "API"));
    let defer = std::future::ready(Ok(()));
    let answered = answer(data, at, (id, true), mode, defer, say).await;
    let told = told.into_inner().unwrap_or_else(PoisonError::into_inner);
    match answered {
        Ok(outcome) => outcome.map(|outcome| (outcome, told)),
        Err(error) => Some((Failed, error.to_string())),
    }
}

pub(in crate::services::chat) async fn api_mode(
    target: Target<'_>,
    io: TurnIo,
    mode: Option<TuiMode>,
) -> SettingResult {
    let channel = target.channel;
    let data = Data {
        shared: target.shared.clone(),
        token: target.token.to_owned(),
        provider: target.shared.provider.clone(),
    };
    let id = chrono::Utc::now().timestamp_micros() as u64;
    if mode.is_some() {
        newest().insert(channel, id);
    }
    if let Some(result) = answer_api(&data, &io, channel, (id, mode)).await {
        return result;
    }
    tokio::spawn(async move {
        let ended = data.shared.mailboxes.turn_finished(channel);
        let (_, notice) = loop {
            ended.wait().await;
            if newest().get(&channel) != Some(&id) {
                return;
            }
            if let Some(result) = answer_api(&data, &io, channel, (id, mode)).await {
                break result;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        };
        let intent = crate::domain::outbound::intent::direct_intent(channel, &notice, false);
        if let Err(error) = data.shared.deliver(intent).await {
            tracing::warn!(channel_id = %channel, %error, "mode change notice not posted");
        }
    });
    let notice = "지금 답이 끝난 뒤 방식을 바꾸고 결과를 채널에 알려요. 그 전에 서버가 다시 시작되면 다시 요청해 주세요.";
    (Deferred, notice.into())
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub async fn api_mode_for_tests(
    data: &Data,
    io: TurnIo,
    channel: ChannelId,
    mode: TuiMode,
) -> SettingResult {
    let target = Target {
        shared: &data.shared,
        token: &data.token,
        channel,
    };
    api_mode(target, io, Some(mode)).await
}

#[cfg(unix)]
#[path = "tuimode/native"]
pub(in crate::services::chat) mod native {
    use std::sync::Arc;

    use super::super::restart::known_conversation;
    use super::{ChannelId, Data, E2eCells, ProviderKind, TuiMode, TurnIo, UserId, ingress};
    use crate::services::chat::actions::restart::hosted::select;
    use crate::services::chat::agy_delivery::official_ready;
    use crate::services::chat::official_range;
    use crate::services::chat::previous_provider_session::canonical_lookup;
    use crate::services::session_host::surface_policy::{Relation, current_mode, mode, relation};
    use crate::services::session_host::terminal_choice::saved_mode;
    pub(super) use crate::services::session_host::terminal_choice::{Mode, switch_mode};
    use crate::services::session_host::terminal_switch::Switch;

    pub(super) fn status(provider: &ProviderKind, channel: u64, old: bool) -> String {
        if let Some(target) = switch_mode(channel) {
            return format!("모드를 바꾸는 중이에요. 바꿀 모드: {}.", target.label());
        }
        let now = current_mode(provider, channel, old);
        let origin = match (saved_mode(channel), relation(channel)) {
            _ if now != mode(provider, channel) => "예전 대화를 이어 감",
            (Some(saved), Relation::Child { .. }) if now != Ok(saved) => "부모 채널을 따름",
            (Some(_), _) => "이 채널에서 직접 지정",
            (None, Relation::Child { .. }) => "부모 채널을 따름",
            (None, _) => "기본값",
        };
        match now {
            Ok(now) => format!("지금 모드: {} ({origin}).", now.label()),
            Err(why) => format!(
                "⚠ 저장된 모드를 확인하지 못했어요. {}",
                super::text_reply::command_reason(why)
            ),
        }
    }

    pub(super) fn refused(why: String) -> String {
        use crate::services::session_host::terminal_choice::SwitchInProgress;
        if why == SwitchInProgress.to_string() {
            return why;
        }
        let why = super::text_reply::command_reason(why);
        format!("모드를 바꾸지 않았어요: {}.", why.trim_end_matches('.'))
    }

    pub(super) async fn authorize(data: &Data, channel: ChannelId) -> Result<(), String> {
        let (shared, provider) = (&data.shared, &data.provider);
        let owner = shared.check_settings_owner(provider, channel).await;
        owner.map_err(|error| error.to_string())?;
        if let Some(why) =
            crate::services::chat::external_sessions::external_refusal(shared, channel).await
        {
            return Err(why.into());
        }
        Ok(())
    }

    pub(super) fn runs_in(data: &Data, channel: ChannelId, (wanted, old): (Mode, bool)) -> bool {
        current_mode(&data.provider, channel.get(), old) == Ok(wanted)
    }

    pub(super) async fn refusal(
        data: &Data,
        channel: ChannelId,
        mode: TuiMode,
    ) -> Result<(Mode, bool), String> {
        authorize(data, channel).await.map_err(refused)?;
        let wanted = match mode {
            TuiMode::On | TuiMode::OnNew => Mode::Tui,
            TuiMode::Off => Mode::Stream,
        };
        let agy = data.provider == ProviderKind::Antigravity;
        if agy && wanted == Mode::Tui && !E2eCells::is_configured_cell(channel.get()) {
            return Err(super::NOT_READY.into());
        }
        let old = agy && super::super::restart::keeps_old(data, channel).await;
        if old && mode == TuiMode::On {
            return Err(super::STARTS_NEW.into());
        }
        Ok((wanted, old))
    }

    pub(super) async fn admit(
        data: &Data,
        (io, channel, (user, name)): (&TurnIo, ChannelId, (UserId, &str)),
        target: (Mode, bool),
    ) -> Result<Option<Switch>, String> {
        use crate::services::chat::input::{
            HeadlessTurnReservation, start::start_reserved_headless_turn_with_owner,
        };
        let (io, name) = (io.clone(), name.to_owned());
        let (shared, token) = (Arc::clone(&data.shared), data.token.clone());
        admit_with(data, channel, target, async move {
            start_reserved_headless_turn_with_owner(
                &io,
                channel,
                "",
                &name,
                user,
                &shared,
                &token,
                None,
                None,
                None,
                None,
                HeadlessTurnReservation::opening(),
            )
            .await
            .map(drop)
            .map_err(|error| error.to_string())
        })
        .await
    }

    pub async fn admit_with(
        data: &Data,
        channel: ChannelId,
        (wanted, old): (Mode, bool),
        start: impl Future<Output = Result<(), String>> + Send + 'static,
    ) -> Result<Option<Switch>, String> {
        let (shared, provider) = (&data.shared, &data.provider);
        let adopted = ingress::adopt_command(shared, channel).await?;
        if current_mode(provider, channel.get(), old)? != wanted && wanted == Mode::Stream {
            let provider = provider.clone();
            tokio::task::spawn_blocking(move || official_ready(&provider, channel.get()))
                .await
                .map_err(|error| error.to_string())??;
        }
        let conversation = known_conversation(data, channel).await;
        let fresh = adopted && !old && conversation.is_none();
        if let Some(pool) = shared.pg_pool.as_ref().filter(|_| fresh) {
            let lookup = canonical_lookup(pool, &shared.token_hash, provider, channel);
            if Switch::save_first_mode(pool, channel.get(), provider, wanted, lookup).await? {
                return Ok(None);
            }
        }
        let at = (shared.pg_pool.as_ref(), provider, channel.get());
        let shared = Arc::clone(shared);
        let opener = Box::new(move || {
            Box::pin(async move {
                let selected = || select(&shared, &shared.provider, channel);
                let id = channel.get();
                let pool = (shared.pg_pool.as_ref()).ok_or("데이터베이스에 연결할 수 없어요")?;
                let before = official_range::conversation(selected().await, id).await;
                use futures::FutureExt;
                let result = std::panic::AssertUnwindSafe(start)
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| Err("mode opener panicked".to_owned()));
                if let Err(error) = result {
                    official_range::abandon(pool, selected().await, id).await;
                    return Err(error);
                }
                let now = official_range::conversation(selected().await, id).await;
                Ok::<_, String>(before.is_some() && now != before)
            }) as _
        });
        Switch::admit_mode(at, (wanted, old), conversation, opener)
            .await
            .map(Some)
    }
}

#[cfg(not(unix))]
#[test]
fn the_refusal_names_the_mode_that_runs_here() {
    assert!(!OFFICIAL_ONLY.contains("화면 모드만"));
    assert!(OFFICIAL_ONLY.contains("공식 통신 방식"));
}
