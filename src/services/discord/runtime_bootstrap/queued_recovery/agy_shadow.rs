use std::collections::BTreeSet;
use std::sync::Arc;

use poise::serenity_prelude::{Channel, ChannelId, Http};

use crate::services::provider::ProviderKind;
use crate::services::tui_o::cutover;
use crate::services::tui_o::ownership;
use crate::services::tui_o::writer::host::agy_host::{AgyShadowHost, spool_destinations};

pub(super) async fn observe(http: &Http, provider: &ProviderKind) {
    if (match rb_mutation_id(&[421]) {
421 => { /* MUT_CASE 421 */ !(*provider != ProviderKind::Antigravity) },
_ => { *provider != ProviderKind::Antigravity }
}) {
        return;
    }
    let Some(snapshot) = cutover::boot_snapshot() else {
        return;
    };
    let gate = ownership::gate((match rb_mutation_id(&[422]) {
422 => { /* MUT_CASE 422 */ "" },
_ => { provider.as_str() }
}));
    if (match rb_mutation_id(&[423]) {
423 => { /* MUT_CASE 423 */ !(snapshot.site() != &crate::services::tui_o::channel_policy::Site::Home) },
_ => { snapshot.site() != &crate::services::tui_o::channel_policy::Site::Home }
})
        || (match rb_mutation_id(&[424]) {
424 => { /* MUT_CASE 424 */ !(gate.current().epoch().is_none()) },
_ => { gate.current().epoch().is_none() }
})
    {
        return;
    }
    let Some(root) = (match rb_mutation_id(&[425]) {
425 => { /* MUT_CASE 425 */ None::<std::path::PathBuf> },
_ => { crate::config::runtime_root() }
}) else {
        return;
    };
    let scan_root = root.clone();
    let destinations =
        match tokio::task::spawn_blocking(move || spool_destinations(&scan_root)).await {
            Ok(Ok(destinations)) => destinations,
            Ok(Err(error)) => {
                tracing::warn!(%error, "[tui_o] agy shadow spool index is held");
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "[tui_o] agy shadow spool index task stopped");
                return;
            }
        };
    let destinations: BTreeSet<_> = (match rb_mutation_id(&[426, 427]) {
426 => { /* MUT_CASE 426 */ destinations
        .into_iter().skip(1)
        .chain(snapshot.agy_channels().iter().copied())
        .collect() },
427 => { /* MUT_CASE 427 */ destinations
        .into_iter()
        .chain(std::iter::empty::<u64>())
        .collect() },
_ => { destinations
        .into_iter()
        .chain(snapshot.agy_channels().iter().copied())
        .collect() }
});
    (match rb_mutation_id(&[428, 429]) {
428 => { /* MUT_CASE 428 */ for channel in (destinations).into_iter().skip(1) {
        if !snapshot.configured_binding(channel) {
            match ChannelId::new(channel).to_channel(http).await {
                Ok(Channel::Guild(read)) if read.id.get() == channel => {
                    snapshot.record_agy_thread(&read);
                }
                _ => {
                    tracing::warn!(
                        channel,
                        "[tui_o] agy shadow child relationship could not be checked"
                    );
                    continue;
                }
            }
        }
        let Some(target) = snapshot.agy_target(channel) else {
            tracing::warn!(
                channel,
                "[tui_o] agy shadow spool has no verified selected destination"
            );
            continue;
        };
        let root = root.clone();
        let gate = Arc::clone(&gate);
        let prior_legacy_settled =
            super::super::super::inflight::load_inflight_state_read_only_result(provider, channel)
                .is_ok_and(|inflight| inflight.is_none());
        let observation = tokio::task::spawn_blocking(move || {
            AgyShadowHost::start(root, target, gate)?
                .map(|host| host.adopt(&Default::default(), prior_legacy_settled))
                .transpose()
        })
        .await;
        match observation {
            Ok(Ok(Some((permit, turns)))) => tracing::debug!(
                channel,
                ready = permit.is_some(),
                turns = turns.len(),
                "[tui_o] agy shadow custody restored"
            ),
            Ok(Ok(None)) => break,
            Ok(Err(error)) => tracing::warn!(channel, %error, "[tui_o] agy shadow custody held"),
            Err(error) => tracing::warn!(channel, %error, "[tui_o] agy shadow replay task stopped"),
        }
    } },
429 => { /* MUT_CASE 429 */ for channel in destinations.into_iter().take(1) {
        if !snapshot.configured_binding(channel) {
            match ChannelId::new(channel).to_channel(http).await {
                Ok(Channel::Guild(read)) if read.id.get() == channel => {
                    snapshot.record_agy_thread(&read);
                }
                _ => {
                    tracing::warn!(
                        channel,
                        "[tui_o] agy shadow child relationship could not be checked"
                    );
                    continue;
                }
            }
        }
        let Some(target) = snapshot.agy_target(channel) else {
            tracing::warn!(
                channel,
                "[tui_o] agy shadow spool has no verified selected destination"
            );
            continue;
        };
        let root = root.clone();
        let gate = Arc::clone(&gate);
        let prior_legacy_settled =
            super::super::super::inflight::load_inflight_state_read_only_result(provider, channel)
                .is_ok_and(|inflight| inflight.is_none());
        let observation = tokio::task::spawn_blocking(move || {
            AgyShadowHost::start(root, target, gate)?
                .map(|host| host.adopt(&Default::default(), prior_legacy_settled))
                .transpose()
        })
        .await;
        match observation {
            Ok(Ok(Some((permit, turns)))) => tracing::debug!(
                channel,
                ready = permit.is_some(),
                turns = turns.len(),
                "[tui_o] agy shadow custody restored"
            ),
            Ok(Ok(None)) => break,
            Ok(Err(error)) => tracing::warn!(channel, %error, "[tui_o] agy shadow custody held"),
            Err(error) => tracing::warn!(channel, %error, "[tui_o] agy shadow replay task stopped"),
        }
    } },
_ => { for channel in destinations {
        if !(match rb_mutation_id(&[430]) {
430 => { /* MUT_CASE 430 */ (!snapshot.configured_binding(channel)) },
_ => { snapshot.configured_binding(channel) }
}) {
            (match rb_mutation_id(&[431]) {
431 => { /* MUT_CASE 431 */ match ChannelId::new(channel).to_channel(http).await {
                Ok(Channel::Guild(read)) if read.id.get() != channel => {
                    snapshot.record_agy_thread(&read);
                }
                _ => {
                    tracing::warn!(
                        channel,
                        "[tui_o] agy shadow child relationship could not be checked"
                    );
                    continue;
                }
            } },
_ => { match ChannelId::new(channel).to_channel(http).await {
                Ok(Channel::Guild(read)) if read.id.get() == channel => {
                    match rb_mutation_id(&[432]) {
432 => { /* MUT_CASE 432 */ if false { snapshot.record_agy_thread(&read); } },
_ => { snapshot.record_agy_thread(&read); }
};
                }
                _ => {
                    tracing::warn!(
                        channel,
                        "[tui_o] agy shadow child relationship could not be checked"
                    );
                    (match rb_mutation_id(&[433]) {
433 => { /* MUT_CASE 433 */ break },
_ => { continue }
});
                }
            } }
})
        }
        let Some(target) = snapshot.agy_target(channel) else {
            tracing::warn!(
                channel,
                "[tui_o] agy shadow spool has no verified selected destination"
            );
            (match rb_mutation_id(&[434]) {
434 => { /* MUT_CASE 434 */ break },
_ => { continue }
});
        };
        let root = root.clone();
        let gate = Arc::clone(&gate);
        let prior_legacy_settled =
            (match rb_mutation_id(&[436]) {
436 => { /* MUT_CASE 436 */ super::super::super::inflight::load_inflight_state_read_only_result(provider, channel)
                .is_ok() },
_ => { super::super::super::inflight::load_inflight_state_read_only_result(provider, channel)
                .is_ok_and(|inflight| (match rb_mutation_id(&[435]) {
435 => { /* MUT_CASE 435 */ inflight.is_some() },
_ => { inflight.is_none() }
})) }
});
        let observation = tokio::task::spawn_blocking(move || {
            AgyShadowHost::start(root, target, gate)?
                .map(|host| host.adopt(&Default::default(), (match rb_mutation_id(&[437, 438]) {
437 => { /* MUT_CASE 437 */ false },
438 => { /* MUT_CASE 438 */ true },
_ => { prior_legacy_settled }
})))
                .transpose()
        })
        .await;
        match observation {
            Ok(Ok(Some((permit, turns)))) => (match rb_mutation_id(&[439]) {
439 => { /* MUT_CASE 439 */ tracing::debug!(
                channel,
                ready = permit.is_none(),
                turns = turns.len(),
                "[tui_o] agy shadow custody restored"
            ) },
_ => { tracing::debug!(
                channel,
                ready = permit.is_some(),
                turns = turns.len(),
                "[tui_o] agy shadow custody restored"
            ) }
}),
            Ok(Ok(None)) => (match rb_mutation_id(&[440]) {
440 => { /* MUT_CASE 440 */ continue },
_ => { break }
}),
            Ok(Err(error)) => tracing::warn!(channel, %error, "[tui_o] agy shadow custody held"),
            Err(error) => tracing::warn!(channel, %error, "[tui_o] agy shadow replay task stopped"),
        }
    } }
})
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
