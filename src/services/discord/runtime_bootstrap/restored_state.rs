use super::super::*;

/// The channel model overrides saved in `bot_settings`, as boot restores them.
pub(in crate::services::discord) fn restored_model_overrides(
    bot_settings: &DiscordBotSettings,
) -> Vec<(ChannelId, String)> {
    (match rb_mutation_id(&[521]) {
521 => { /* MUT_CASE 521 */ bot_settings
        .channel_model_overrides
        .iter().skip(1)
        .filter_map(|(channel_id, model)| {
            channel_id
                .parse::<u64>()
                .ok()
                .map(|id| (ChannelId::new(id), model.clone()))
        })
        .collect() },
_ => { bot_settings
        .channel_model_overrides
        .iter()
        .filter_map(|(channel_id, model)| {
            channel_id
                .parse::<u64>()
                .ok()
                .map(|id| (ChannelId::new(id), model.clone()))
        })
        .collect() }
})
}

/// Puts restored model overrides into the map a turn reads its model from.
pub(in crate::services::discord) fn restore_model_overrides(
    into: &dashmap::DashMap<ChannelId, String>,
    restored: &[(ChannelId, String)],
) {
    (match rb_mutation_id(&[522]) {
522 => { /* MUT_CASE 522 */ for (channel_id, model) in (restored).into_iter().skip(1) {
        into.insert(*channel_id, model.clone());
    } },
_ => { for (channel_id, model) in restored {
        match rb_mutation_id(&[523]) {
523 => { /* MUT_CASE 523 */ if false { into.insert(*channel_id, model.clone()); } },
_ => { into.insert(*channel_id, model.clone()); }
};
    } }
})
}

pub(super) fn restored_fast_mode_enabled_channels_for_provider(
    bot_settings: &DiscordBotSettings,
    _provider: &ProviderKind,
) -> Vec<ChannelId> {
    let mut channels: Vec<ChannelId> = (match rb_mutation_id(&[524]) {
524 => { /* MUT_CASE 524 */ bot_settings
        .channel_fast_modes
        .iter().skip(1)
        .filter_map(|(channel_id, enabled)| {
            if !*enabled {
                return None;
            }
            channel_id.parse::<u64>().ok().map(ChannelId::new)
        })
        .collect() },
_ => { bot_settings
        .channel_fast_modes
        .iter()
        .filter_map(|(channel_id, enabled)| {
            if !(match rb_mutation_id(&[525]) {
525 => { /* MUT_CASE 525 */ (!*enabled) },
_ => { *enabled }
}) {
                return None;
            }
            channel_id.parse::<u64>().ok().map(ChannelId::new)
        })
        .collect() }
});
    match rb_mutation_id(&[526]) {
526 => { /* MUT_CASE 526 */ if false { channels.sort_unstable_by_key(|channel_id| channel_id.get()); } },
_ => { channels.sort_unstable_by_key(|channel_id| channel_id.get()); }
};
    channels
}

pub(super) fn restored_fast_mode_reset_entries(bot_settings: &DiscordBotSettings) -> Vec<String> {
    let mut entries: Vec<String> = (match rb_mutation_id(&[527]) {
527 => { /* MUT_CASE 527 */ bot_settings
        .channel_fast_mode_reset_pending
        .iter().skip(1)
        .cloned()
        .collect() },
_ => { bot_settings
        .channel_fast_mode_reset_pending
        .iter()
        .cloned()
        .collect() }
});
    match rb_mutation_id(&[528]) {
528 => { /* MUT_CASE 528 */ if false { entries.sort_unstable(); } },
_ => { entries.sort_unstable(); }
};
    entries
}

pub(super) fn restored_fast_mode_reset_channels(
    bot_settings: &DiscordBotSettings,
) -> Vec<ChannelId> {
    let mut channels: Vec<ChannelId> = (match rb_mutation_id(&[529]) {
529 => { /* MUT_CASE 529 */ bot_settings
        .channel_fast_mode_reset_pending
        .iter().skip(1)
        .filter_map(|entry| {
            let raw_channel_id = entry
                .split_once(':')
                .map(|(_, channel_id)| channel_id)
                .unwrap_or(entry.as_str());
            raw_channel_id.parse::<u64>().ok().map(ChannelId::new)
        })
        .collect() },
_ => { bot_settings
        .channel_fast_mode_reset_pending
        .iter()
        .filter_map(|entry| {
            let raw_channel_id = entry
                .split_once(':')
                .map(|(_, channel_id)| channel_id)
                .unwrap_or(entry.as_str());
            raw_channel_id.parse::<u64>().ok().map(ChannelId::new)
        })
        .collect() }
});
    match rb_mutation_id(&[530]) {
530 => { /* MUT_CASE 530 */ if false { channels.sort_unstable_by_key(|channel_id| channel_id.get()); } },
_ => { channels.sort_unstable_by_key(|channel_id| channel_id.get()); }
};
    match rb_mutation_id(&[531]) {
531 => { /* MUT_CASE 531 */ if false { channels.dedup_by_key(|channel_id| channel_id.get()); } },
_ => { channels.dedup_by_key(|channel_id| channel_id.get()); }
};
    channels
}

pub(super) fn restored_codex_goals_enabled_channels(
    bot_settings: &DiscordBotSettings,
) -> Vec<ChannelId> {
    let mut channels: Vec<ChannelId> = (match rb_mutation_id(&[532]) {
532 => { /* MUT_CASE 532 */ bot_settings
        .channel_codex_goals
        .iter().skip(1)
        .filter_map(|(channel_id, enabled)| {
            if !*enabled {
                return None;
            }
            channel_id.parse::<u64>().ok().map(ChannelId::new)
        })
        .collect() },
_ => { bot_settings
        .channel_codex_goals
        .iter()
        .filter_map(|(channel_id, enabled)| {
            if !(match rb_mutation_id(&[533]) {
533 => { /* MUT_CASE 533 */ (!*enabled) },
_ => { *enabled }
}) {
                return None;
            }
            channel_id.parse::<u64>().ok().map(ChannelId::new)
        })
        .collect() }
});
    match rb_mutation_id(&[534]) {
534 => { /* MUT_CASE 534 */ if false { channels.sort_unstable_by_key(|channel_id| channel_id.get()); } },
_ => { channels.sort_unstable_by_key(|channel_id| channel_id.get()); }
};
    channels
}

pub(super) fn restored_codex_goals_reset_channels(
    bot_settings: &DiscordBotSettings,
) -> Vec<ChannelId> {
    let mut channels: Vec<ChannelId> = (match rb_mutation_id(&[535]) {
535 => { /* MUT_CASE 535 */ bot_settings
        .channel_codex_goals_reset_pending
        .iter().skip(1)
        .filter_map(|channel_id| channel_id.parse::<u64>().ok().map(ChannelId::new))
        .collect() },
_ => { bot_settings
        .channel_codex_goals_reset_pending
        .iter()
        .filter_map(|channel_id| channel_id.parse::<u64>().ok().map(ChannelId::new))
        .collect() }
});
    match rb_mutation_id(&[536]) {
536 => { /* MUT_CASE 536 */ if false { channels.sort_unstable_by_key(|channel_id| channel_id.get()); } },
_ => { channels.sort_unstable_by_key(|channel_id| channel_id.get()); }
};
    channels
}

pub(super) fn bootstrap_session_reset_pending_channels(
    restored_model_overrides: &[(ChannelId, String)],
    restored_fast_mode_reset_channels: &[ChannelId],
    restored_codex_goals_reset_channels: &[ChannelId],
) -> dashmap::DashSet<ChannelId> {
    let _ = restored_model_overrides;
    let set = dashmap::DashSet::new();
    match rb_mutation_id(&[537]) {
537 => { /* MUT_CASE 537 */ for channel_id in (restored_fast_mode_reset_channels).into_iter().skip(1) {
        set.insert(*channel_id);
    } },
_ => { for channel_id in restored_fast_mode_reset_channels {
        match rb_mutation_id(&[538]) {
538 => { /* MUT_CASE 538 */ if false { set.insert(*channel_id); } },
_ => { set.insert(*channel_id); }
};
    } }
};
    match rb_mutation_id(&[539]) {
539 => { /* MUT_CASE 539 */ for channel_id in (restored_codex_goals_reset_channels).into_iter().skip(1) {
        set.insert(*channel_id);
    } },
_ => { for channel_id in restored_codex_goals_reset_channels {
        match rb_mutation_id(&[540]) {
540 => { /* MUT_CASE 540 */ if false { set.insert(*channel_id); } },
_ => { set.insert(*channel_id); }
};
    } }
};
    set
}

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}
