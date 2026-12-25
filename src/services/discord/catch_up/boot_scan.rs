use poise::serenity_prelude::{ChannelId, cache::Cache};

#[derive(Default)]
pub(super) struct BootScans {
    unchanged: usize,
    changed: usize,
    unproven: usize,
}

impl BootScans {
    pub(super) fn skips(
        &mut self,
        announced: Option<u64>,
        read_through: Option<u64>,
        retry_owed: bool,
    ) -> bool {
        let unchanged = !retry_owed && announced.is_some() && announced == read_through;
        if unchanged {
            self.unchanged += 1;
        } else if announced.is_some() && read_through.is_some() {
            self.changed += 1;
        } else {
            self.unproven += 1;
        }
        unchanged
    }

    pub(super) fn log(&self, provider: &str, elapsed: std::time::Duration) {
        tracing::info!(target: "agentdesk::services::discord::catch_up",
            provider,
            skipped = self.unchanged,
            scanned = self.changed + self.unproven,
            scanned_changed = self.changed,
            scanned_unproven = self.unproven,
            elapsed_ms = elapsed.as_millis() as u64,
            "boot catch-up channel scans"
        );
    }
}

pub(super) fn gateway_last_message_id(cache: &Cache, channel: ChannelId) -> Option<u64> {
    cache.guilds().into_iter().find_map(|id| {
        let guild = cache.guild(id)?;
        guild
            .channels
            .get(&channel)
            .or_else(|| guild.threads.iter().find(|thread| thread.id == channel))?
            .last_message_id
            .map(|id| id.get())
    })
}
