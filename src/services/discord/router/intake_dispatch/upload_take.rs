use poise::serenity_prelude::ChannelId;
use std::cell::RefCell;

struct UploadHook {
    channel: ChannelId,
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}
thread_local! { static UPLOAD_TAKE: RefCell<Option<UploadHook>> = const { RefCell::new(None) }; }
pub(in crate::services::discord::router) struct UploadTakeProbe(ChannelId);

impl UploadTakeProbe {
    pub(in crate::services::discord::router) fn pause(
        self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        pause_upload_take(self.0)
    }
}

pub(in crate::services::discord::router) async fn after_upload_take(
    channel: ChannelId,
) -> UploadTakeProbe {
    let hook = UPLOAD_TAKE.with(|slot| {
        if slot
            .borrow()
            .as_ref()
            .is_some_and(|hook| hook.channel == channel)
        {
            slot.borrow_mut().take()
        } else {
            None
        }
    });
    if let Some(hook) = hook {
        hook.entered.send(()).unwrap();
        hook.release.await.unwrap();
    }
    UploadTakeProbe(channel)
}
pub(super) fn pause_upload_take(
    channel: ChannelId,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (entered, observed) = tokio::sync::oneshot::channel();
    let (resume, release) = tokio::sync::oneshot::channel();
    UPLOAD_TAKE.with(|slot| {
        *slot.borrow_mut() = Some(UploadHook {
            channel,
            entered,
            release,
        })
    });
    (observed, resume)
}
