use super::*;

pub static BRIDGE_COMPLETION_PROBE: std::sync::Mutex<
    Option<(ChannelId, tokio::sync::oneshot::Sender<()>)>,
> = std::sync::Mutex::new(None);
pub(super) fn observe_bridge_completion(channel: ChannelId, task: tokio::task::JoinHandle<()>) {
    let probe = {
        let mut slot = BRIDGE_COMPLETION_PROBE.lock().unwrap();
        if slot.as_ref().is_some_and(|probe| probe.0 == channel) {
            slot.take()
        } else {
            None
        }
    };
    if let Some((_, completed)) = probe {
        tokio::spawn(async move {
            task.await.unwrap();
            let _ = completed.send(());
        });
    }
}
