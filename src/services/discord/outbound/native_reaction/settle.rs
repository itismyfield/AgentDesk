use crate::services::discord::SharedData;
use crate::services::tui_o::writer::DiscordPort;
use std::{path::Path, sync::Arc};
use tokio::time::Instant;

pub(crate) async fn advance(
    _root: &Path,
    _path: &Path,
    _shared: &Arc<SharedData>,
    _port: &impl DiscordPort,
    _now: u64,
    _deadline: Instant,
) -> Result<(), String> {
    Ok(())
}
