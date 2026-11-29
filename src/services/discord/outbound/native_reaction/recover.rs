use crate::services::tui_input::human_frame::history::v2::Registry;
use std::path::Path;

pub(crate) fn scan(_root: &Path, _registry: &Registry, _now: u64) -> Result<usize, String> {
    Ok(0)
}
