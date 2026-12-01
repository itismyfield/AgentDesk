use crate::services::turn_orchestrator::ChannelMailboxHandle;

pub(crate) async fn v2_cold_fixture(
    mailbox: &ChannelMailboxHandle,
    path: std::path::PathBuf,
    attempt: serde_json::Value,
    frame: String,
    channel: u64,
) -> Result<(), String> {
    let trusted = crate::config::runtime_root()
        .ok_or("runtime root absent")?
        .join("runtime");
    let path = if path.starts_with(&trusted) {
        path
    } else {
        trusted
            .join("discord_pending_queue/cold-matrix")
            .join(format!(
                "{channel}-{}",
                path.file_name()
                    .ok_or("fixture filename absent")?
                    .to_string_lossy()
            ))
    };
    mailbox
        .v2_adopt(path, format!("cold-scope-{channel}"))
        .await?;
    mailbox.v2_request(move |slot| {
        let owner=slot.as_mut().ok_or("owner absent")?;
        let id=8_000_000_000_100_000_000u64+channel;
        let original=serde_json::from_value(serde_json::json!({"author_id":7,"channel_id":channel,"message_id":id,"source_message_ids":[id],"queued_generation":1,"text":frame})).map_err(|e|e.to_string())?;
        owner.enqueue_fixture(&original).map_err(|e|format!("{e:?}"))?;
        owner.reserve(serde_json::from_value(attempt).map_err(|e|e.to_string())?,serde_json::from_value(serde_json::json!({"frame":frame,"digest":"fixture","attribution":{}})).map_err(|e|e.to_string())?)?;
        Ok(())
    }).await
}
