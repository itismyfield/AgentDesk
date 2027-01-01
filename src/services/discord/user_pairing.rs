use crate::services::chat::formatting::text_reply;

use std::time::Duration;

use poise::serenity_prelude as discord;
use sqlx::PgPool;
use uuid::Uuid;

use super::decisions::runtime::dm_binding;
use super::outbound::bot_http;
use super::status::HealthRegistry;
use super::{Data, Error, SharedData, decision_forums};
use crate::db::postgres::PooledAdvisoryLock;
use crate::db::user_sessions::{self, ClaimedPairing, PairingFor, PairingState, Press, Secret};

const BUTTON: &str = "adk_pair:";
const LOCK: &str = "device_pairing_end";
const KINDS: [PairingFor; 2] = [PairingFor::Browser, PairingFor::Mobile];
const DM_LIMIT: Duration = Duration::from_secs(20);
const LAPSED: &str = "시간이 지난 요청이에요. 연결하던 화면에서 다시 해 주세요.";

async fn owner(shared: &SharedData) -> Option<discord::UserId> {
    let id = shared.settings.read().await.owner_user_id;
    id.filter(|id| *id != 0).map(discord::UserId::new)
}

pub async fn sweep(
    pool: &PgPool,
    registry: &HealthRegistry,
    shared: &SharedData,
    bot: u64,
) -> Result<(), Error> {
    let ctx = bot_http::context(&shared.http);
    let (Some(ctx), Some(owner)) = (ctx, owner(shared).await) else {
        return Ok(());
    };
    let lock = PooledAdvisoryLock::acquire(pool, LOCK, &bot.to_string()).await?;
    let ended = end_lapsed(pool, &ctx.http, bot).await;
    lock.unlock().await?;
    ended?;
    for kind in KINDS {
        for (pairing_id, approver) in user_sessions::waiting_dms(pool, kind, owner.get()).await? {
            let sending = async {
                let (channel, provider) = dm_binding(pool, &approver).await?;
                let bound = registry.bound(channel, &provider).await?;
                if !std::ptr::eq(bound.as_ref(), shared) {
                    return Ok(());
                }
                send_claimed(pool, &ctx.http, bot, kind, pairing_id).await
            };
            if let Err::<(), Error>(error) = sending.await {
                tracing::warn!(%pairing_id, %error, "device pairing request left for the next check");
            }
        }
    }
    Ok(())
}

async fn send_claimed(
    pool: &PgPool,
    http: &discord::Http,
    bot: u64,
    kind: PairingFor,
    pairing_id: Uuid,
) -> Result<(), Error> {
    let button = Secret::generate();
    let claimed = user_sessions::claim_dm(pool, kind, pairing_id, bot, &button.hash).await?;
    let Some(claimed) = claimed else {
        return Ok(());
    };
    let sending = send(http, kind, &claimed, &button.token);
    let sent = match tokio::time::timeout(DM_LIMIT, sending).await {
        Ok(Ok(message)) => {
            tracing::info!(%pairing_id, message_id = %message.id, "device pairing DM sent");
            Some((message.channel_id.get(), message.id.get()))
        }
        Ok(Err(error)) => {
            tracing::warn!(%pairing_id, %error, "device pairing DM failed");
            None
        }
        Err(_) => {
            tracing::warn!(%pairing_id, "device pairing DM timed out");
            None
        }
    };
    user_sessions::settle_dm(pool, kind, pairing_id, sent).await?;
    Ok(())
}

async fn end_lapsed(pool: &PgPool, http: &discord::Http, bot: u64) -> Result<(), Error> {
    for kind in KINDS {
        for (pairing_id, channel, message) in user_sessions::lapsed_dms(pool, kind, bot).await? {
            let edit = discord::EditMessage::new()
                .content(LAPSED)
                .components(Vec::new());
            let edited =
                super::http::dispatch_channel_edit(http, channel.parse()?, message.parse()?, edit)
                    .await;
            if let Err(error) = edited
                && !matches!(decision_forums::status(&error), Some(403 | 404))
            {
                tracing::warn!(%pairing_id, %error, "expired device pairing DM left for the next check");
                continue;
            }
            user_sessions::forget_dm(pool, kind, pairing_id).await?;
        }
    }
    Ok(())
}

async fn send(
    http: &discord::Http,
    kind: PairingFor,
    claimed: &ClaimedPairing,
    token: &str,
) -> Result<discord::Message, Error> {
    let approver = discord::UserId::new(claimed.discord_user_id.parse()?);
    let (title, device, suffix) = match kind {
        PairingFor::Browser => (
            "대시보드 기기 연결 요청",
            format!("브라우저: {}", claimed.device),
            "",
        ),
        PairingFor::Mobile => (
            "폰 앱 기기 연결 요청",
            format!("기기: `{}`", claimed.device.replace('`', "'")),
            "m",
        ),
    };
    let text = format!(
        "{title}\n확인 숫자: **{}**\n요청 시각: <t:{}:f>\n{device}\n\n화면의 숫자와 같을 때만 누르세요.",
        claimed.display_code,
        claimed.created_at.timestamp(),
    );
    let button = |action: &str, label: &str, style| {
        discord::CreateButton::new(format!("{BUTTON}{action}{suffix}:{token}"))
            .label(label)
            .style(style)
    };
    let row = discord::CreateActionRow::Buttons(vec![
        button("a", "이 기기 연결", discord::ButtonStyle::Success),
        button("r", "거절", discord::ButtonStyle::Danger),
    ]);
    let channel =
        adk_runtime::services::discord_http::admitted(approver.create_dm_channel(http)).await?;
    let sent = super::http::send_channel_message_with_components(
        http,
        super::ids::channel_id(channel.id),
        &text,
        vec![row],
    )
    .await;
    Ok(sent?)
}

pub async fn component(
    ctx: &discord::Context,
    click: &discord::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    let Some(button) = click.data.custom_id.strip_prefix(BUTTON) else {
        return Ok(false);
    };
    let (kind, approve, token) = match button.split_once(':') {
        Some(("a", token)) => (PairingFor::Browser, true, token),
        Some(("r", token)) => (PairingFor::Browser, false, token),
        Some(("am", token)) => (PairingFor::Mobile, true, token),
        Some(("rm", token)) => (PairingFor::Mobile, false, token),
        _ => return Ok(true),
    };
    let Some(pool) = data.shared.pg_pool.as_ref() else {
        return Ok(true);
    };
    let Some(owner) = owner(&data.shared).await.filter(|_| !click.user.bot) else {
        return Ok(true);
    };
    let hash = user_sessions::hash(token);
    let (owner, presser) = (owner.get(), click.user.id.get());
    if user_sessions::may_press(pool, kind, &hash, owner, presser).await? == Some(false) {
        tracing::warn!(user_id = %click.user.id, "device pairing button refused: not the approver");
        return Ok(true);
    }
    let ack = click.defer(ctx).await;
    let pressed = user_sessions::press(pool, kind, &hash, presser, approve).await?;
    ack?;
    let answer = match pressed {
        Press::Decided if approve && kind == PairingFor::Mobile => {
            "이 기기를 승인했어요. 폰 앱으로 돌아가세요."
        }
        Press::Decided if approve => "이 기기를 연결했어요. 대시보드 화면으로 돌아가세요.",
        Press::Decided => "연결 요청을 거절했어요.",
        Press::Late(PairingState::Approved | PairingState::Consumed) => {
            "이미 연결을 승인한 요청이에요."
        }
        Press::Late(PairingState::Rejected) => "이미 거절한 요청이에요.",
        Press::Late(PairingState::Pending | PairingState::Expired) | Press::Unknown => LAPSED,
    };
    let edit = text_reply::edit().content(answer).components(Vec::new());
    click.edit_response(ctx, edit).await?;
    Ok(true)
}
