//! An input notice stands only while the registry holds no delivery of its message; the custody
//! copy that raised it is kept as it is.
use super::{Notice, NoticeKind};
use crate::services::tui_input::human_frame::history::v2::native_delivery::Delivered;
use std::path::Path;

pub(super) fn queue_owns_notice(notice: &Notice, channel: u64, anchor: u64) -> bool {
    let Some((provider_dir, root)) = notice.dir.parent().zip(notice.dir.ancestors().nth(3)) else {
        return false;
    };
    let provider = provider_dir.file_name().and_then(|name| name.to_str());
    notice.input_namespaces.iter().any(|namespace| {
        let Some((prefix, token)) = namespace.split_once('/') else {
            return false;
        };
        if Some(prefix) != provider
            || Path::new(token).file_name() != Some(std::ffi::OsStr::new(token))
        {
            return false;
        }
        let path = root
            .join("discord_pending_queue")
            .join(namespace)
            .join(format!("{channel}.json"));
        crate::services::turn_orchestrator::queued_head::v2::actor::owns_retained_notice(
            &path, namespace, anchor,
        )
    })
}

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

/// Whether the channel's binding log now binds a Claude session other than the one the unsent
/// input was typed into; an unreadable or empty log keeps the notice.
pub(super) fn rebound_elsewhere(channel: u64, input_session: Option<&str>) -> bool {
    use crate::services::tui_prompt_dedupe::binding_events::{BindingTarget, binding_events_since};
    let (Some(input_session), Ok(events)) = (input_session, binding_events_since(channel, 0))
    else {
        return false;
    };
    let current = events.iter().rev().find_map(|event| match &event.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. }
            if event.provider == "claude" =>
        {
            Some(source.session_id.as_str())
        }
        _ => None,
    });
    current.is_some_and(|current| current != input_session)
}
