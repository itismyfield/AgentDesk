use super::*;
use crate::services::tui_prompt_dedupe::binding_events as p5;

pub(super) fn collect(
    channel: u64,
    provider: &ProviderKind,
) -> Result<Vec<p5::BindingEvent>, String> {
    if *provider != ProviderKind::Codex {
        return Ok(Vec::new());
    }
    let records = p5::records_strict(channel)
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("binding metadata history: {error:?}"))?;
    if records.iter().any(|event| {
        event.channel_id != channel
            || event.provider != provider.as_str()
            || event.tmux_session.trim().is_empty()
    }) {
        return Err("foreign or blank binding metadata".into());
    }
    Ok(records)
}

#[cfg(test)]
#[path = "binding_metadata_tests.rs"]
mod tests;
