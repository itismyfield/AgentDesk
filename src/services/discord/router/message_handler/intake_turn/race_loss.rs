use super::*;

pub(super) async fn restore_uploads(
    shared: &SharedData,
    channel: ChannelId,
    uploads: &mut crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    taken: Option<(usize, bool)>,
    owned: bool,
) -> Result<(), Error> {
    let restore = match (taken, owned) {
        (Some((count, cleared)), true) => (uploads.drain(..count).collect(), Some(cleared)),
        (_, false) => (std::mem::take(uploads), taken.map(|(_, cleared)| cleared)),
        (None, true) => return Ok(()),
    };
    if restore.0.is_empty() && restore.1.is_none() {
        return Ok(());
    }
    if crate::services::discord::admin_host_guard::return_intake_input(shared, channel, restore)
        .await
    {
        Ok(())
    } else {
        Err("could not restore session uploads after deferred intake".into())
    }
}

#[cfg(test)]
#[path = "race_loss/requeue_tests.rs"]
mod race_loss_requeue_tests;

#[cfg(test)]
mod mailbox_reaction_tests;
