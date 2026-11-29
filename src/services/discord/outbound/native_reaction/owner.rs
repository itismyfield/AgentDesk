use crate::services::discord::inflight::InflightTurnState;
use crate::services::tui_input::human_frame::history::v2::Registry;
use std::{future::Future, path::Path};

pub(super) async fn owns_row(
    _root: &Path,
    _registry: &Registry,
    _row: &InflightTurnState,
    _holds: impl Future<Output = bool>,
) -> Result<bool, String> {
    Ok(false)
}
