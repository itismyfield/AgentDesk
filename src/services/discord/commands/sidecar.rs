use crate::services::chat::formatting::text_reply;
use poise::CreateReply;

use super::super::sidecar_interaction::{
    build_sidecar_components, list_sidecar_devices_on, remember_sidecar_pending, sidecar_local_mac,
};
use super::super::{Error, formatting::Context};

/// /sidecar — iPad Sidecar 연결/해제 (호스트 Mac·기기를 드롭다운으로 선택)
#[poise::command(slash_command, rename = "sidecar")]
pub(in crate::services::chat) async fn cmd_sidecar(ctx: Context<'_>) -> Result<(), Error> {
    authorize_command!(ctx, "/sidecar");
    ctx.defer_ephemeral().await?;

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
                    "**Sidecar 연결**\n호스트 Mac을 고르면 해당 Mac의 기기 목록이 갱신돼요. 기기를 선택한 후 `연결`(또는 `해제`)을 누르세요.",
                )
                .components(components),
        )
        .await?
        .id()
        .await?;

    remember_sidecar_pending(posted, ctx, local_mac.map(str::to_owned), devices);
    Ok(())
}
