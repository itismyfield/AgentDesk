use super::*;

use crate::services::cluster::attachment_transfer::store::ReadError;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;

pub struct ChannelInput {
    shared: Arc<SharedData>,
    channel: ChannelId,
    pub uploads: PendingUploads,
    taken: Option<(usize, bool)>,
    queued: bool,
}

impl ChannelInput {
    pub fn new(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        uploads: PendingUploads,
        queued: bool,
    ) -> Self {
        Self {
            shared: shared.clone(),
            channel,
            uploads,
            queued,
            taken: None,
        }
    }

    pub async fn take(&mut self) -> bool {
        if let Some((_, cleared)) = self.taken {
            return cleared;
        }
        let mut data = self.shared.core.lock().await;
        let Some(session) = data.sessions.get_mut(&self.channel) else {
            return false;
        };
        let cleared = std::mem::take(&mut session.cleared);
        self.taken = Some((session.pending_uploads.len(), cleared));
        self.uploads
            .splice(0..0, std::mem::take(&mut session.pending_uploads));
        cleared
    }

    pub async fn prepare_uploads(
        &mut self,
        pool: Option<&sqlx::PgPool>,
        cancel: &CancelToken,
    ) -> Result<materialize::MaterializedUploads, ReadError> {
        let prepared = super::super::input_payload::prepare_uploads(&self.uploads, pool).await;
        if let Err(error) = &prepared {
            if matches!(error, ReadError::Rejected(_)) {
                self.uploads.clear();
            }
            self.deferred(cancel, None).await;
        }
        prepared
    }

    pub async fn restore(&mut self) -> Result<(), Error> {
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
        if self.shared.return_intake_input(self.channel, restore).await {
            Ok(())
        } else {
            Err("could not restore session uploads after deferred intake".into())
        }
    }

    pub async fn deferred(&mut self, cancel: &CancelToken, refusal: Option<&SetupError>) {
        if cancel.cancel_source_kind()
            == Some(crate::services::provider::CancelSource::ExplicitStop)
            || matches!(refusal, Some(SetupError::AlreadySettled(_)))
        {
            return;
        }
        if let Err(error) = self.restore().await {
            tracing::warn!(channel_id = self.channel.get(), %error, "deferred input unavailable");
        }
    }
}

#[cfg(test)]
#[path = "race_loss/requeue_tests.rs"]
mod race_loss_requeue_tests;

#[cfg(test)]
#[path = "race_loss/mailbox_reaction_tests.rs"]
mod mailbox_reaction_tests;
