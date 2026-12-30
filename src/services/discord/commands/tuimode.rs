use super::super::{Data, Error, check_auth, formatting::Context};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum TuiMode {
    #[name = "on"]
    On,
    #[name = "off"]
    Off,
    #[name = "on-new"]
    OnNew,
}

#[cfg(unix)]
const NOT_READY: &str = "agy의 화면 모드는 아직 준비 중이에요. 지금 방식 그대로 써 주세요.";

#[cfg(unix)]
const STARTS_NEW: &str = "이 채널의 agy 대화는 예전 폴더에 있어서 화면 모드에서는 이어지지 않아요. 켜면 새 대화로 시작하고, 새 대화는 개인 agy 목록에도 보여요. 그래도 켜려면 `/tuimode on-new`를 골라 주세요. 지금 대화를 계속하려면 그대로 두면 돼요.";

#[cfg(not(unix))]
const OFFICIAL_ONLY: &str =
    "Windows에서는 화면 모드를 실행할 수 없어서 공식 통신 방식으로만 답해요.";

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
    let gate = mode.map(|_| data.shared.begin_mode_switch(at.1, &id.to_string()));
    defer.await?;
    #[cfg(unix)]
    {
        use native::{Mode, STOPS_ANSWER, admit, status};
        let http = provider_http(&data.shared.http, at.0);
        if let Err(why) = ingress::command_thread(
            &crate::services::chat::outbound::channel::turn_io(&http),
            at.1,
        )
        .await
        {
            tracing::warn!(channel_id = %at.1, %why, "tuimode thread lookup failed");
            return say("상위 채널을 확인하지 못했어요. 잠시 후 다시 시도해 주세요.".into()).await;
        }
        let wanted = mode.map(|mode| match mode {
            TuiMode::On | TuiMode::OnNew => Mode::Tui,
            TuiMode::Off => Mode::Stream,
        });
        if wanted.is_some()
            && let Err(why) = native::authorize(data, at.1).await
        {
            return say(native::refused(why)).await;
        }
        let agy = data.provider == ProviderKind::Antigravity;
        let Some((wanted, gate)) = wanted.zip(gate) else {
            let old = agy && super::restart::keeps_old(data, at.1).await;
            return say(status(&data.provider, at.1.get(), old)).await;
        };
        let (gate, operation) = match gate.await {
            Ok(admission) => admission,
            Err(response) => return say(response).await,
        };
        if agy && wanted == Mode::Tui && !E2eCells::is_configured_cell(at.1.get()) {
            return say(NOT_READY.into()).await;
        }
        let old = agy && super::restart::keeps_old(data, at.1).await;
        if old && matches!(mode, Some(TuiMode::On)) {
            return say(STARTS_NEW.into()).await;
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
                return say(response).await;
            }
            Err(why) => {
                tracing::warn!(channel_id = %at.1, why, "tuimode refused");
                return say(native::refused(why)).await;
            }
        };
        let id = id.to_string();
        let by = (id.as_str(), "/tuimode", at.2.name.as_str());
        super::restart::run_switch(data, at.1, (switch, Ok(gate)), by, STOPS_ANSWER, say).await
    }
    #[cfg(not(unix))]
    {
        let _ = (data, at, id, mode);
        say(OFFICIAL_ONLY.into()).await
    }
}

#[cfg(unix)]
#[path = "tuimode/native"]
pub(in crate::services::chat) mod native {
    use std::sync::Arc;

    use super::super::restart::known_conversation;
    use super::{ChannelId, Data, ProviderKind, ids, ingress, serenity};
    use crate::services::chat::actions::restart::hosted::select;
    use crate::services::chat::agy_delivery::official_ready;
    use crate::services::chat::official_range;
    use crate::services::chat::previous_provider_session::canonical_lookup;
    use crate::services::session_host::surface_policy::{Relation, current_mode, mode, relation};
    pub(super) use crate::services::session_host::terminal_choice::Mode;
    use crate::services::session_host::terminal_choice::{saved_mode, switch_mode};
    use crate::services::session_host::terminal_switch::Switch;

    pub(in crate::services::chat::actions) const STOPS_ANSWER: &str =
        "진행 중인 답변은 여기서 멈춰요. 이미 나온 글은 남아요.";

    pub(super) fn status(provider: &ProviderKind, channel: u64, old: bool) -> String {
        if let Some(target) = switch_mode(channel) {
            return format!("모드를 바꾸는 중이에요. 바꿀 모드: {}.", target.label());
        }
        let now = current_mode(provider, channel, old);
        let origin = match (saved_mode(channel), relation(channel)) {
            _ if now != mode(provider, channel) => "예전 대화를 이어 감",
            (Some(saved), Relation::Child { .. }) if now != Ok(saved) => "상위 채널을 따름",
            (Some(_), _) => "이 채널에서 직접 지정",
            (None, Relation::Child { .. }) => "상위 채널을 따름",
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

    pub(super) async fn admit(
        data: &Data,
        (ctx, channel, user): (&serenity::Context, ChannelId, &serenity::User),
        target: (Mode, bool),
    ) -> Result<Option<Switch>, String> {
        use crate::services::chat::input::{
            HeadlessTurnReservation, start::start_reserved_headless_turn_with_owner,
        };
        let (http, user) = (ctx.http.clone(), user.clone());
        let (shared, token) = (Arc::clone(&data.shared), data.token.clone());
        admit_with(data, channel, target, async move {
            start_reserved_headless_turn_with_owner(
                &crate::services::chat::outbound::channel::turn_io(&http),
                channel,
                "",
                &user.name,
                ids::user_id(user.id),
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
        let refresh = {
            let shared = Arc::clone(shared);
            async move {
                let config = crate::config_live_reload::current();
                let tui_o = config
                    .as_deref()
                    .map(crate::services::tui_o::channel_policy::tui_o_of);
                (shared.runtime_ports.refresh_writers)(&shared, &shared.provider, tui_o).await;
            }
        };
        if let Some(pool) = shared.pg_pool.as_ref().filter(|_| fresh) {
            let lookup = canonical_lookup(pool, &shared.token_hash, provider, channel);
            if Switch::save_first_mode(pool, channel.get(), wanted, lookup).await? {
                if wanted == Mode::Tui && *provider != ProviderKind::Antigravity {
                    refresh.await;
                }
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
                let open = async {
                    use crate::services::hosted_launch::{o_bootstrap_base, o_writer_ready};
                    use crate::services::session_host::terminal_switch::SETTLE_WAIT;
                    use crate::services::tui_o::cutover::intake_route::{
                        prepare_screen, provider_kind,
                    };
                    use crate::services::turn_host::bootstrap_watched;

                    if wanted == Mode::Tui
                        && let Some(kind) = provider_kind(shared.provider.as_str())
                        && !o_writer_ready(id, kind)
                    {
                        let bootstrap = || {
                            bootstrap_watched(&shared.provider, id) && o_bootstrap_base(id, kind)
                        };
                        tokio::time::timeout(SETTLE_WAIT, prepare_screen(id, refresh, bootstrap))
                            .await
                            .map_err(|_| "화면 기록기 준비 시간이 초과됐어요")??;
                    }
                    start.await
                };
                let result = std::panic::AssertUnwindSafe(open)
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
