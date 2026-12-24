pub fn enqueue_completed_singletons(
    provider: &crate::services::provider::ProviderKind,
    token_hash: &str,
) -> usize {
    use super::{runtime_store, status_panel_orphan_store, status_panel_singleton_store};
    let Some(singletons) = runtime_store::discord_status_panel_singletons_root() else {
        return 0;
    };
    let directory = singletons.join(provider.as_str()).join(token_hash);
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return 0,
        Err(error) => {
            tracing::warn!(%error, "could not inspect retired status-panel singleton bindings");
            return 0;
        }
    };
    let mut queued = 0;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let Some(channel) = path
            .file_stem()
            .and_then(|value| value.to_str())
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|channel| *channel != 0)
        else {
            continue;
        };
        let Some(binding) = status_panel_singleton_store::load(provider, token_hash, channel)
        else {
            continue;
        };
        if super::is_synthetic_headless_message_id_raw(binding.panel_message_id) {
            continue;
        }
        if let Err(error) = status_panel_orphan_store::enqueue_retired_singleton(
            provider,
            token_hash,
            channel,
            binding.panel_message_id,
        ) {
            tracing::warn!(
                channel,
                ?error,
                "could not queue retired completed status-panel singleton"
            );
            continue;
        }
        if status_panel_singleton_store::clear_if_current_generation_in_root(
            &singletons,
            provider,
            token_hash,
            channel,
            binding,
        ) {
            queued += 1;
        }
    }
    queued
}

#[cfg(test)]
#[path = "footer_retirement_boot_tests.rs"]
mod boot_tests;
