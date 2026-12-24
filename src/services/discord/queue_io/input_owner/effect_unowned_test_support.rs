use super::*;

pub(super) async fn release(
    mailbox: &ChannelMailboxHandle,
    key: AttemptRef,
    died: bool,
    now: u64,
) -> Result<(), String> {
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            if !died && owner.release_reserved(&key)? {
                return Ok(());
            }
            match owner.active_attempt() {
                Ok(active) if active == key => owner.settle(&key, false, now),
                _ => Ok(()),
            }
        })
        .await
}

pub(super) async fn settle(
    mailbox: &ChannelMailboxHandle,
    key: AttemptRef,
    delivered: bool,
    now: u64,
) -> Result<(), String> {
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            owner.settle(&key, delivered, now)
        })
        .await
}
