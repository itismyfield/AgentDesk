use crate::config::runtime_settings::{BootWriterReader, WriterChannelsConfig};
use crate::config::{Config, TuiOConfig};

fn writer(config: &Config) -> &WriterChannelsConfig {
    &TuiOConfig::or_default(config.tui_o.as_ref()).writer
}

pub(super) fn server_auth_token(old: &Config, new: &Config, _: BootWriterReader) -> bool {
    old.server.auth_token != new.server.auth_token
}

pub(super) fn discord_bot_tokens(old: &Config, new: &Config, _: BootWriterReader) -> bool {
    let old = &old.discord.bots;
    let new = &new.discord.bots;
    old.len() != new.len()
        || old
            .iter()
            .any(|(name, bot)| new.get(name).is_none_or(|next| next.token != bot.token))
}

pub(super) fn tui_o_writer_channels(old: &Config, new: &Config, boot: BootWriterReader) -> bool {
    boot()
        .map(|boot| boot.selected.clone())
        .unwrap_or_else(|| old.configured_channels())
        != new.configured_channels()
}

pub(super) fn tui_o_writer_dormant_channels(
    old: &Config,
    new: &Config,
    boot: BootWriterReader,
) -> bool {
    boot()
        .map(|boot| boot.dormant.clone())
        .unwrap_or_else(|| writer(old).dormant_channels.clone())
        != writer(new).dormant_channels
}

pub(super) fn tui_o_writer_late_adopt(old: &Config, new: &Config, boot: BootWriterReader) -> bool {
    let capable = boot()
        .map(|boot| boot.late_adopt)
        .unwrap_or_else(|| writer(old).late_adopt());
    writer(new).late_adopt() && !capable
}
