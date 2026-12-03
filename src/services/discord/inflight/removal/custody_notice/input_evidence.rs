//! An input notice stands only while the registry holds no delivery of its message; the custody
//! copy that raised it is kept as it is.
use super::{Notice, NoticeKind};
use crate::services::tui_input::human_frame::history::v2::native_delivery::Delivered;
use std::path::Path;

/// Withdraws the input notice of a message some native attempt has since delivered. `cache`
/// holds the registry evidence read once for a pass over `root`'s custody.
pub(super) fn drop_delivered_input(
    notice: &mut Notice,
    root: &Path,
    cache: &mut Option<Delivered>,
) {
    let Some(NoticeKind::InputNotSent { channel, anchor }) = notice.kind else {
        return;
    };
    let delivered = cache.get_or_insert_with(|| {
        let provider = notice.session.strip_prefix("boot_custody/");
        let provider = provider
            .and_then(|rest| rest.split_once('/'))
            .map(|(p, _)| p);
        let frames = root.join("injected_frames.json");
        Delivered::read(&frames, provider.unwrap_or_default()).unwrap_or_else(|error| {
            tracing::warn!(%error, "input notice delivery evidence unreadable; notice kept");
            Delivered::default()
        })
    });
    if delivered.contains(channel, anchor) {
        notice.kind = None;
        notice.input_executed = true;
    }
}
