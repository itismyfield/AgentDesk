use crate::services::cluster::attachment_transfer::materialize;
use crate::services::cluster::attachment_transfer::uploads::Upload;
use crate::services::discord::settings::channel_upload_dir;

pub async fn prepare_busy_uploads(
    channel_id: crate::domain::ids::ChannelId,
    uploads: &[Upload],
    pool: Option<&sqlx::PgPool>,
) -> Result<Vec<String>, String> {
    if uploads.is_empty() {
        return Ok(Vec::new());
    }
    let prepared = materialize::prepare(uploads, pool)
        .await
        .map_err(|e| e.to_string())?;
    if !prepared.has_materialized_files() {
        return Ok(prepared.records);
    }
    let directory = channel_upload_dir(channel_id).ok_or("cannot resolve upload directory")?;
    tokio::task::spawn_blocking(move || prepared.copy_into(&directory))
        .await
        .map_err(|error| error.to_string())?
}
