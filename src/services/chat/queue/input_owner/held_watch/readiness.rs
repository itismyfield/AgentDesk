use std::sync::Arc;

use super::super::drive::{Drive, Front, arm_deadline};

pub async fn hold(drive: Arc<Drive>, front: &Front) {
    hold_with(drive, front, false).await;
}

#[cfg(unix)]
pub async fn hold_identity(drive: Arc<Drive>, front: &Front) {
    hold_with(drive, front, true).await;
}

async fn hold_with(drive: Arc<Drive>, front: &Front, identity: bool) {
    let (front, now) = (
        front.clone(),
        chrono::Utc::now().timestamp_millis().max(0) as u64,
    );
    let held = drive.mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        #[cfg(unix)]
        if identity {
            return owner
                .hold_identity(&front, "busy_identity_unproven", now)
                .map(drop);
        }
        owner
            .hold_readiness(&front, "busy_readiness_unproven", now)
            .map(drop)
    });
    match held.await {
        Ok(()) => arm_deadline(drive),
        Err(error) => {
            let kind = if identity { "identity" } else { "readiness" };
            tracing::warn!(channel_id = drive.channel, %error, "{kind} hold has no deadline")
        }
    }
}
