//! A restarted owner settles a head whose window passed, requeues proven-unsent retained inputs,
//! then posts the notices it owes.
use crate::services::turn_orchestrator::ChannelMailboxHandle;

/// Adopts the channel's queue file unless its owner already holds it, then settles and notifies.
pub async fn recover_owner(
    handle: &ChannelMailboxHandle,
    (path, namespace): (std::path::PathBuf, String),
    notices: Option<(&sqlx::PgPool, Option<super::notice::HttpSource<'_>>)>,
    (provider, channel, now): (&str, u64, u64),
) -> Result<usize, String> {
    let pre_key_hold = crate::services::claude_tui::owner_input::pre_key_hold_enabled(channel);
    handle.v2_ensure(path, namespace).await?;
    handle
        .v2_request(move |slot| slot.as_mut().ok_or("no input owner")?.boot_tick(now))
        .await?;
    // A Decision original whose event failed leaves before the requeue could put it back.
    if let Some((pool, _)) = notices {
        crate::services::discord::decision_drain::settle_channel(pool, handle, channel).await;
    }
    // Settle retained custody before the notice drain.
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no input owner")?;
            owner.recover_retained_inputs(pre_key_hold).map(drop)
        })
        .await?;
    // The drain also settles the receipts a removal committed before the restart still owes.
    match notices {
        Some((pool, http)) => super::notice::drain(pool, handle, provider, channel, http).await,
        None => Ok(0),
    }
}

#[cfg(unix)]
pub(super) async fn drive_state(
    handle: &ChannelMailboxHandle,
    notices: bool,
) -> Option<crate::services::turn_orchestrator::queued_head::v2::DriveState> {
    handle
        .v2_request(move |slot| Ok(slot.as_ref().and_then(|owner| owner.drive_state(notices))))
        .await
        .ok()
        .flatten()
}

#[cfg(all(test, unix))]
#[path = "owed_drop_tests.rs"]
mod owed_drop_tests;
