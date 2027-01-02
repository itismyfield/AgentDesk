use super::super::{Data, Error, check_auth, formatting::Context};
pub use super::text_command_match::TuiMode;
use crate::domain::ids::ChannelId;
#[cfg(unix)]
use crate::domain::provider::ProviderKind;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
#[cfg(unix)]
use crate::services::chat::queue::input_owner::{ingress, restart_gate};
#[cfg(unix)]
use crate::services::chat::{outbound::bot_http::provider_http, status::e2e_cells::E2eCells};
use poise::serenity_prelude as serenity;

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
    let at = (ctx.serenity_context(), channel, user);
    answer(data, at, ctx.id(), mode, ctx.defer(), say).await
}

pub(super) async fn answer<F: Future<Output = Result<(), Error>>>(
    data: &Data,
    at: (&serenity::Context, ChannelId, &serenity::User),
    id: u64,
    mode: Option<TuiMode>,
    defer: impl Future<Output = Result<(), serenity::Error>>,
    say: impl Fn(String) -> F,
) -> Result<(), Error> {
    #[cfg(unix)]
    {
        let http = provider_http(&data.shared.http, at.0);
        let io = crate::services::chat::outbound::channel::turn_io(&http);
        let by = (id.to_string(), "/tuimode", at.2.name.as_str());
        let at = (io, at.1, Some(ids::user_id(at.2.id)));
        apply(data, at, by, mode, defer, say).await?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        defer.await?;
        let _ = (data, at, id, mode);
        say(OFFICIAL_ONLY.into()).await
    }
}

#[cfg(unix)]
use crate::domain::ids::UserId;
#[cfg(unix)]
use crate::services::chat::{mailbox_probe::channel_runs_turn, shared_state::TurnIo};

#[cfg(unix)]
fn wanted_mode(mode: TuiMode) -> native::Mode {
    match mode {
        TuiMode::On | TuiMode::OnNew => native::Mode::Tui,
        TuiMode::Off => native::Mode::Stream,
    }
}

#[cfg(unix)]
pub(crate) async fn apply<F: Future<Output = Result<(), Error>>>(
    data: &Data,
    (io, channel, user): (TurnIo, ChannelId, Option<UserId>),
    (id, command, actor): (String, &'static str, &str),
    mode: Option<TuiMode>,
    defer: impl Future<Output = Result<(), serenity::Error>>,
    say: impl Fn(String) -> F,
) -> Result<Option<native::Mode>, Error> {
    use crate::services::session_host::surface_policy::{Relation, current_mode, relation};
    use native::{Mode, admit, refused};
    let shared = &data.shared;
    let gate = mode.map(|mode| {
        let next = user.map(|_| (wanted_mode(mode), matches!(mode, TuiMode::OnNew)));
        shared.begin_mode_switch(channel, &id, next)
    });
    defer.await?;
    let reject = async |why: String| {
        say(why).await?;
        Ok::<_, Error>(None)
    };
    if let Err(why) = ingress::command_thread(&io, channel).await {
        tracing::warn!(%channel, %why, "tuimode thread lookup failed");
        return reject(
            "스레드의 부모 채널을 확인하지 못했어요. 잠시 뒤 다시 시도해 주세요.".into(),
        )
        .await;
    }
    if user.is_none()
        && mode.is_some()
        && !matches!(relation(channel.get()), Relation::Child { .. })
    {
        return reject("부모 채널은 바꿀 수 없어요. 스레드 번호를 지정해 주세요.".into()).await;
    }
    let agy = data.provider == ProviderKind::Antigravity;
    let Some((mode, gate)) = mode.zip(gate) else {
        let old = agy && super::restart::keeps_old(data, channel).await;
        let now = current_mode(&data.provider, channel.get(), old);
        say(native::status(&data.provider, channel.get(), &now)).await?;
        return Ok(now.ok());
    };
    if let Err(why) = native::authorize(data, channel).await {
        return reject(refused(why)).await;
    }
    let wanted = wanted_mode(mode);
    if agy && wanted == Mode::Tui && !E2eCells::is_configured_cell(channel.get()) {
        return reject(NOT_READY.into()).await;
    }
    let continues = agy && matches!(mode, TuiMode::On);
    if continues && super::restart::keeps_old(data, channel).await {
        return reject(STARTS_NEW.into()).await;
    }
    let (gate, operation) = match gate.await {
        Ok(admission) => admission,
        Err(response) => return reject(response).await,
    };
    if user.is_none() && channel_runs_turn(&data.shared, channel).await {
        return reject(
            "답하는 중이라 모드를 바꾸지 않았어요. 답이 끝나면 다시 시도해 주세요.".into(),
        )
        .await;
    }
    let old = agy && super::restart::keeps_old(data, channel).await;
    if old && continues {
        return reject(STARTS_NEW.into()).await;
    }
    let owner = (io, channel, actor.to_owned(), user);
    match admit(data, owner, (wanted, old)).await {
        Ok(Some(mut switch)) => {
            switch.order = id.parse().unwrap_or_default();
            let outcome = switch.outcome.clone();
            let by = (id.as_str(), command, actor);
            super::restart::run_switch(data, channel, (switch, Ok(gate)), by, say).await?;
            if !outcome.succeeded() {
                return Ok(None);
            }
        }
        Ok(None) => {
            let suffix = if wanted == Mode::Tui { "로" } else { "으로" };
            let response = format!("다음 글부터 {}{suffix} 답해요.", wanted.label());
            restart_gate::remember(&operation, response.clone());
            data.shared.resume_after_settings(channel).await;
            say(response).await?;
        }
        Err(why) => {
            tracing::warn!(%channel, why, "tuimode refused");
            return reject(refused(why)).await;
        }
    }
    Ok(Some(wanted))
}

#[cfg(unix)]
const DEPARTED_TERMINAL_POLL: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(unix)]
impl Data {
    pub(in crate::services::chat) fn close_departed_terminal(self, channel: ChannelId) {
        use crate::services::session_host::terminal_choice::{Mode, saved_mode, terminal_open};
        tokio::spawn(async move {
            let provider = self.provider.as_str();
            let mut worked = false;
            while terminal_open(channel.get(), provider)
                && saved_mode(channel.get()) != Some(Mode::Tui)
            {
                let closed = match self.terminal_busy(channel).await {
                    Ok(busy) if busy || worked => {
                        worked = busy;
                        Ok(false)
                    }
                    Ok(_) => self.leave_terminal(channel).await,
                    Err(error) => Err(error),
                };
                match closed {
                    Ok(true) => return,
                    Ok(false) => tokio::time::sleep(DEPARTED_TERMINAL_POLL).await,
                    Err(error) => {
                        tracing::warn!(%channel, %error, "departed AI terminal not closed");
                        return;
                    }
                }
            }
        });
    }

    async fn terminal_busy(&self, channel: ChannelId) -> Result<bool, Error> {
        use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord};
        use crate::services::chat::actions::control::native::settlement::terminal_works;
        use crate::services::chat::previous_provider_session::canonical_lookup;
        let shared = &self.shared;
        let pool = shared.pg_pool.as_ref().ok_or("채널 저장소가 없습니다.")?;
        if channel_runs_turn(shared, channel).await
            || crate::db::agents::background(pool, channel.get(), self.provider.as_str()).await?
        {
            return Ok(true);
        }
        match canonical_lookup(pool, &shared.token_hash, &self.provider, channel).await {
            HostedLookup::Found(row) => match row.record {
                HostedRecord::Known(host) => Ok(terminal_works(host, channel, true).await?),
                _ => Ok(false),
            },
            _ => Ok(false),
        }
    }

    pub(in crate::services::chat) fn leave_terminal(
        &self,
        channel: ChannelId,
    ) -> futures::future::BoxFuture<'_, Result<bool, Error>> {
        use crate::services::chat::runtime_store::channel_prefs::settle_move;
        use crate::services::session_host::terminal_choice::terminal_open;
        Box::pin(async move {
            let (shared, provider) = (&self.shared, self.provider.as_str());
            if !terminal_open(channel.get(), provider) {
                return Ok(true);
            }
            if self.terminal_busy(channel).await? {
                return Ok(false);
            }
            let id = uuid::Uuid::new_v4().to_string();
            let (gate, _) = shared.begin_mode_switch(channel, &id, None).await?;
            let to = (native::Mode::Stream, false);
            let pool = shared.pg_pool.clone().ok_or("채널 저장소가 없습니다.")?;
            let settled = async move { settle_move(&pool, channel.get(), None).await };
            if let Some(switch) = native::admit_with(self, channel, to, settled).await? {
                let by = (id.as_str(), "/model", "channel-ai");
                let quiet = |_: String| async { Ok(()) };
                super::restart::run_switch(self, channel, (switch, Ok(gate)), by, quiet).await?;
            }
            Ok(!terminal_open(channel.get(), provider))
        })
    }
}

#[cfg(unix)]
pub async fn resume_interrupted(data: &Data) {
    use crate::services::chat::runtime_store::channel_prefs::end_asked_move;
    use crate::services::session_host::terminal_switch::{interrupted, tell};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (shared, token) = (&data.shared, &data.token);
    let Some(pool) = shared.pg_pool.clone() else {
        return;
    };
    let asked = interrupted(&pool, &shared.provider).await;
    let asked = asked.inspect_err(|error| tracing::warn!(error, "interrupted modes unread"));
    for (channel, mode, asked) in asked.unwrap_or_default() {
        let Some(io) = shared.gateway_io(ChannelId::new(channel)) else {
            continue;
        };
        let data = Data {
            shared: shared.clone(),
            token: token.to_owned(),
            provider: shared.provider.clone(),
        };
        let pool = pool.clone();
        let mut resumed = Box::pin(async move {
            let key = asked.at.to_rfc3339();
            let told = AtomicUsize::new(0);
            let say = |text: String| {
                let key = format!("{key}:{}", told.fetch_add(1, Ordering::Relaxed));
                let (pool, provider) = (&pool, data.provider.as_str());
                async move {
                    tell(pool, (channel, provider, &key), "tuimode.resumed", &text)
                        .await
                        .map_err(Error::from)
                }
            };
            let recovered = async {
                while !data.shared.restart.reconcile_done.load(Ordering::Acquire) {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
                Ok(())
            };
            let wanted = match mode {
                native::Mode::Tui if asked.new => TuiMode::OnNew,
                native::Mode::Tui => TuiMode::On,
                native::Mode::Stream => TuiMode::Off,
            };
            let at = (io, ChannelId::new(channel), Some(UserId::new(1)));
            let by = (key.clone(), "/tuimode", "restart");
            if let Err(error) = apply(&data, at, by, Some(wanted), recovered, say).await {
                tracing::warn!(channel, %error, "an interrupted mode switch is kept for the next start");
                return;
            }
            if let Err(error) = end_asked_move(&pool, channel, &asked).await {
                tracing::warn!(channel, error, "an interrupted mode switch is kept");
            }
        });
        if futures::poll!(resumed.as_mut()).is_pending() {
            tokio::spawn(resumed);
        }
    }
}

#[cfg(unix)]
#[path = "tuimode/native"]
pub(in crate::services::chat) mod native {
    use std::sync::Arc;

    use super::super::restart::known_conversation;
    use super::{ChannelId, Data, ProviderKind, TurnIo, UserId, ingress};
    use crate::services::chat::actions::restart_hosted::select;
    use crate::services::chat::agy_delivery::official_ready;
    use crate::services::chat::official_range;
    use crate::services::chat::previous_provider_session::canonical_lookup;
    use crate::services::session_host::surface_policy::{Relation, current_mode, mode, relation};
    pub(crate) use crate::services::session_host::terminal_choice::Mode;
    use crate::services::session_host::terminal_choice::{saved_mode, switch_mode};
    use crate::services::session_host::terminal_switch::Switch;

    pub(super) fn status(
        provider: &ProviderKind,
        channel: u64,
        now: &Result<Mode, String>,
    ) -> String {
        if let Some(target) = switch_mode(channel) {
            return format!("모드를 바꾸는 중이에요. 바꿀 모드: {}.", target.label());
        }

        let origin = match (saved_mode(channel), relation(channel)) {
            _ if *now != mode(provider, channel) => "예전 대화를 이어 감",
            (Some(saved), Relation::Child { .. }) if *now != Ok(saved) => "부모 채널을 따름",
            (Some(_), _) => "이 채널에서 직접 지정",
            (None, Relation::Child { .. }) => "부모 채널을 따름",
            (None, _) => "기본값",
        };
        match now {
            Ok(now) => format!("지금 모드: {} ({origin}).", now.label()),
            Err(why) => format!(
                "⚠ 저장된 모드를 확인하지 못했어요. {}",
                super::text_reply::command_reason(why.clone())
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

    pub(super) async fn admit(
        data: &Data,
        (io, channel, name, user): (TurnIo, ChannelId, String, Option<UserId>),
        target: (Mode, bool),
    ) -> Result<Option<Switch>, String> {
        use crate::services::chat::input::{
            HeadlessTurnReservation, start::start_reserved_headless_turn_with_owner,
        };
        let (wanted, old) = target;
        if wanted == Mode::Stream && current_mode(&data.provider, channel.get(), old)? != wanted {
            official_ready(&data.provider, channel.get(), &data.shared.settings).await?;
        }
        let (shared, token) = (Arc::clone(&data.shared), data.token.clone());
        admit_with(data, channel, target, async move {
            start_reserved_headless_turn_with_owner(
                &io,
                channel,
                "",
                &name,
                user.unwrap_or_else(|| UserId::new(1)),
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
