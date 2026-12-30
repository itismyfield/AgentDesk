use crate::domain::ids::ChannelId;
use poise::serenity_prelude::cache::Cache;

#[derive(Default)]
pub(super) struct ChannelScans {
    pub(super) unchanged: usize,
    pub(super) read_requests: usize,
    changed: usize,
    unlisted: usize,
    unread: usize,
}

impl ChannelScans {
    pub(super) fn skips(
        &mut self,
        announced: Option<u64>,
        read_through: Option<u64>,
        retry_owed: bool,
    ) -> bool {
        let unchanged = !retry_owed && announced.is_some() && announced == read_through;
        if unchanged {
            self.unchanged += 1;
        } else if announced.is_none() {
            self.unlisted += 1;
        } else if read_through.is_none() {
            self.unread += 1;
        } else {
            self.changed += 1;
        }
        unchanged
    }

    pub(super) fn log(&self, provider: &str, elapsed: std::time::Duration) {
        let unproven = self.unlisted + self.unread;
        tracing::info!(target: "agentdesk::services::discord::catch_up",
            provider,
            skipped = self.unchanged,
            scanned = self.changed + unproven,
            scanned_changed = self.changed,
            scanned_unproven = unproven,
            scanned_unlisted = self.unlisted,
            scanned_unread = self.unread,
            elapsed_ms = elapsed.as_millis() as u64,
            "boot catch-up channel scans"
        );
    }
}

pub(super) fn holds_unread(
    announced: Option<u64>,
    read_through: Option<u64>,
    channel: ChannelId,
) -> bool {
    announced > Some(read_through.unwrap_or(channel.get()))
}

pub(super) fn gateway_read_target(cache: &Cache, channel: ChannelId) -> Option<u64> {
    let channel = crate::services::chat::ids::sdk_channel(channel);
    cache.guilds().into_iter().find_map(|id| {
        let guild = cache.guild(id)?;
        let listed = guild
            .channels
            .get(&channel)
            .or_else(|| guild.threads.iter().find(|thread| thread.id == channel))?;
        Some(listed.last_message_id.map_or(channel.get(), |id| id.get()))
    })
}
