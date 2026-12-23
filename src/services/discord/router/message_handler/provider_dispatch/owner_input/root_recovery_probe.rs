use super::*;
use std::sync::mpsc::{Receiver, Sender};

pub(crate) type RootRecoveryLaunch = Box<dyn FnOnce(OwnerTurn, &str) -> Result<(), String>>;

pub(crate) enum RootRecoveryDriveEvent {
    Handoff(u64, Result<(), String>),
}

type RootRecoveryDriveProbes = std::collections::HashMap<ChannelId, Sender<RootRecoveryDriveEvent>>;

static ROOT_RECOVERY_DRIVE_PROBES: std::sync::LazyLock<Mutex<RootRecoveryDriveProbes>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) struct RootRecoveryDriveProbe {
    channel: ChannelId,
}

impl Drop for RootRecoveryDriveProbe {
    fn drop(&mut self) {
        ROOT_RECOVERY_DRIVE_PROBES
            .lock()
            .unwrap()
            .remove(&self.channel);
    }
}

pub(crate) fn install_root_recovery_drive_probe(
    channel: ChannelId,
) -> (RootRecoveryDriveProbe, Receiver<RootRecoveryDriveEvent>) {
    let (sender, receiver) = std::sync::mpsc::channel();
    assert!(
        ROOT_RECOVERY_DRIVE_PROBES
            .lock()
            .unwrap()
            .insert(channel, sender)
            .is_none()
    );
    (RootRecoveryDriveProbe { channel }, receiver)
}

pub(crate) fn observe_root_recovery_handoff(
    channel: u64,
    message: u64,
    result: &Result<(), String>,
) {
    if let Some(sender) = ROOT_RECOVERY_DRIVE_PROBES
        .lock()
        .unwrap()
        .get(&ChannelId::new(channel))
    {
        let _ = sender.send(RootRecoveryDriveEvent::Handoff(message, result.clone()));
    }
}

thread_local! {
    static ROOT_RECOVERY_LAUNCH: std::cell::RefCell<Option<(ChannelId, RootRecoveryLaunch)>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) struct RootRecoveryLaunchGuard;

impl Drop for RootRecoveryLaunchGuard {
    fn drop(&mut self) {
        ROOT_RECOVERY_LAUNCH.with(|slot| slot.borrow_mut().take());
    }
}

pub(crate) fn install_root_recovery_launch(
    channel: ChannelId,
    launch: RootRecoveryLaunch,
) -> RootRecoveryLaunchGuard {
    ROOT_RECOVERY_LAUNCH.with(|slot| {
        assert!(slot.replace(Some((channel, launch))).is_none());
    });
    RootRecoveryLaunchGuard
}

pub(crate) fn root_recovery_launch(
    channel: ChannelId,
    owner: OwnerTurn,
    text: &str,
) -> Result<OwnerTurn, Result<(), String>> {
    let launch = ROOT_RECOVERY_LAUNCH.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.as_ref()
            .is_some_and(|(wanted, _)| *wanted == channel)
            .then(|| slot.take().unwrap().1)
    });
    match launch {
        Some(launch) => Err(launch(owner, text)),
        None => Ok(owner),
    }
}
