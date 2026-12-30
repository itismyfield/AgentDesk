use super::*;

use crate::services::cluster::attachment_transfer::uploads::PendingUploads;

#[derive(Default)]
pub struct ChannelInput {
    pub uploads: PendingUploads,
    taken: Option<(usize, bool)>,
    queued: bool,
}

impl ChannelInput {
    pub fn new(uploads: PendingUploads, queued: bool) -> Self {
        Self {
            uploads,
            queued,
            taken: None,
        }
    }

    pub async fn take(&mut self, shared: &SharedData, channel: ChannelId) -> bool {
        if let Some((_, cleared)) = self.taken {
            return cleared;
        }
        let mut data = shared.core.lock().await;
        let Some(session) = data.sessions.get_mut(&channel) else {
            return false;
        };
        let cleared = std::mem::take(&mut session.cleared);
        self.taken = Some((session.pending_uploads.len(), cleared));
        self.uploads
            .splice(0..0, std::mem::take(&mut session.pending_uploads));
        cleared
    }

    pub async fn restore(&mut self, shared: &SharedData, channel: ChannelId) -> Result<(), Error> {
        let cleared = self.taken.take().map(|(count, cleared)| {
            if self.queued {
                self.uploads.truncate(count);
            }
            cleared
        });
        if cleared.is_none() && (self.queued || self.uploads.is_empty()) {
            return Ok(());
        }
        let restore = (std::mem::take(&mut self.uploads), cleared);
        if shared.return_intake_input(channel, restore).await {
            Ok(())
        } else {
            Err("could not restore session uploads after deferred intake".into())
        }
    }

    pub async fn deferred(
        &mut self,
        shared: &SharedData,
        channel: ChannelId,
        cancel: &CancelToken,
        refusal: Option<&SetupError>,
    ) {
        if cancel.cancel_source_kind()
            == Some(crate::services::provider::CancelSource::ExplicitStop)
            || matches!(refusal, Some(SetupError::AlreadySettled(_)))
        {
            return;
        }
        if let Err(error) = self.restore(shared, channel).await {
            tracing::warn!(channel_id = channel.get(), %error, "deferred input unavailable");
        }
    }
}

#[cfg(test)]
#[path = "race_loss/requeue_tests.rs"]
mod race_loss_requeue_tests;

#[cfg(test)]
#[path = "race_loss/mailbox_reaction_tests.rs"]
mod mailbox_reaction_tests;
