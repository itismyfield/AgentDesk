use crate::services::discord::text_reply;
use poise::CreateReply;

use super::super::sidecar_interaction::{
    build_sidecar_components, list_sidecar_devices_on, remember_sidecar_pending, sidecar_local_mac,
};
use super::super::{Context, Error, check_auth};

/// /sidecar — iPad Sidecar 연결/해제 (호스트 Mac·기기를 드롭다운으로 선택)
#[poise::command(slash_command, rename = "sidecar")]
pub(in crate::services::discord) async fn cmd_sidecar(ctx: Context<'_>) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    log_command_received!(ctx.channel_id().get(), user_name, "/sidecar");

    let local_mac = sidecar_local_mac();
    let devices = match local_mac {
        Some(mac) => list_sidecar_devices_on(mac).await,
        None => Vec::new(),
    };
    let components = build_sidecar_components(&devices, local_mac, None);
    if components.is_empty() {
        text_reply::send(
            ctx,
            CreateReply::default()
                .ephemeral(true)
                .content("등록된 Sidecar 호스트가 없습니다."),
        )
        .await?;
        return Ok(());
    }

    let posted = text_reply::send(ctx,
            CreateReply::default()
                .ephemeral(true)
                .content(
                    "**Sidecar 연결**\n호스트 Mac을 고르면 기기 목록이 그 Mac 기준으로 갱신됩니다. 기기 선택 후 `연결`(또는 `해제`)을 누르세요.",
                )
                .components(components),
        )
        .await?
        .id()
        .await?;

    remember_sidecar_pending(posted, user_id, local_mac.map(str::to_owned), devices);
    Ok(())
}
