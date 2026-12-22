//! A restarted owner settles a head whose window passed, requeues proven-unsent retained inputs,
//! projects its history, then posts the notices it owes. A projection failure is only logged.
use crate::services::tui_input::human_frame::history::v2::Registry;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

/// Adopts the channel's queue file unless its owner already holds it, then settles, projects and
/// notifies.
pub async fn recover(
    handle: &ChannelMailboxHandle,
    (path, namespace): (std::path::PathBuf, String),
    history: Registry,
    pool: Option<&sqlx::PgPool>,
    (provider, channel, now): (&str, u64, u64),
) -> Result<usize, String> {
    recover_owner(
        handle,
        (path, namespace),
        Some(history),
        pool,
        (provider, channel, now),
    )
    .await
}

pub async fn recover_owner(
    handle: &ChannelMailboxHandle,
    (path, namespace): (std::path::PathBuf, String),
    history: Option<Registry>,
    pool: Option<&sqlx::PgPool>,
    (provider, channel, now): (&str, u64, u64),
) -> Result<usize, String> {
    let pre_key_hold = crate::services::claude_tui::owner_input::pre_key_hold_enabled(channel);
    handle.v2_ensure(path, namespace).await?;
    handle
        .v2_request(move |slot| slot.as_mut().ok_or("no input owner")?.boot_tick(now))
        .await?;
    // A Decision original whose event failed leaves before the requeue could put it back.
    if let Some(pool) = pool {
        crate::services::discord::decision_drain::settle_channel(pool, handle, channel).await;
    }
    // Settle retained custody before the notice drain.
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no input owner")?;
            owner.recover_retained_inputs(pre_key_hold).map(drop)
        })
        .await?;
    if let Some(history) = history {
        let synced = handle
            .v2_request(move |slot| {
                slot.as_ref()
                    .ok_or("no input owner")?
                    .sync_history(&history)
            })
            .await;
        if let Err(error) = synced {
            tracing::warn!(%error, channel, "input owner history projection failed after restart");
        }
    }
    // The drain also settles the receipts a removal committed before the restart still owes.
    match pool {
        Some(pool) => super::notice::drain(pool, handle, provider, channel).await,
        None => Ok(0),
    }
}

#[cfg(unix)]
pub(super) async fn drive_state(
    drive: &super::drive::Drive,
    notices: bool,
) -> Option<crate::services::turn_orchestrator::queued_head::v2::DriveState> {
    let (state, delivered) = drive
        .mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no input owner")?;
            let delivered = notices.then(|| owner.take_delivered_notices());
            Ok((owner.drive_state(notices), delivered))
        })
        .await
        .ok()?;
    if let (Some(sender), Some(messages)) = (&drive.notice, delivered) {
        for message in messages {
            sender.delivered(drive.channel, message);
        }
    }
    state
}

#[cfg(all(test, unix))]
#[path = "owed_drop_tests.rs"]
mod owed_drop_tests;
