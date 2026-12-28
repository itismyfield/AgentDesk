use crate::services::turn_orchestrator::ChannelMailboxHandle;

#[cfg(any(test, feature = "test-support"))]
pub async fn recover_owner(
    handle: &ChannelMailboxHandle,
    (path, namespace): (std::path::PathBuf, String),
    notices: Option<(
        &sqlx::PgPool,
        Option<&std::sync::Arc<crate::services::discord::SharedData>>,
    )>,
    (provider, channel, now): (&str, u64, u64),
) -> Result<usize, String> {
    prepare_owner(
        handle,
        (path, namespace),
        notices.map(|(pool, _)| pool),
        channel,
        now,
    )
    .await?;
    match notices {
        Some((pool, runtime)) => {
            super::notice::drain(pool, handle, provider, channel, runtime).await
        }
        None => Ok(0),
    }
}

pub async fn prepare_owner(
    handle: &ChannelMailboxHandle,
    (path, namespace): (std::path::PathBuf, String),
    pool: Option<&sqlx::PgPool>,
    channel: u64,
    now: u64,
) -> Result<(), String> {
    let pre_key_hold = crate::services::claude_tui::owner_input::pre_key_hold_enabled(channel);
    handle.v2_ensure(path, namespace).await?;
    handle
        .v2_request(move |slot| slot.as_mut().ok_or("no input owner")?.boot_tick(now))
        .await?;
    if let Some(pool) = pool {
        crate::services::discord::decision_drain::settle_channel(pool, handle, channel).await;
    }
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no input owner")?;
            owner.recover_retained_inputs(pre_key_hold).map(drop)
        })
        .await
}

#[cfg(all(test, unix))]
#[path = "owed_drop_tests.rs"]
mod owed_drop_tests;
