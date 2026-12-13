use super::*;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

#[derive(Clone)]
pub(crate) struct SettlementProbe {
    pub(crate) settled: std::sync::mpsc::Sender<()>,
    pub(crate) created: Arc<std::sync::atomic::AtomicUsize>,
}

pub(crate) static SETTLEMENT_PROBES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<u64, SettlementProbe>>,
> = std::sync::OnceLock::new();

pub(crate) fn observe_settlement(channel: u64, previous: Option<Owed>) -> Option<Owed> {
    let probe = SETTLEMENT_PROBES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .get(&channel)
        .cloned();
    let Some(probe) = probe else {
        return previous;
    };
    probe
        .created
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    Some(Arc::new(move || {
        let (probe, previous) = (probe.clone(), previous.clone());
        Box::pin(async move {
            if let Some(previous) = previous {
                previous().await;
            }
            let _ = probe.settled.send(());
        })
    }))
}

pub(crate) type RootRecoveryLaunch = Box<dyn FnOnce(OwnerTurn, &str) -> Result<(), String>>;

pub(crate) enum RootRecoveryDriveEvent {
    Handoff(u64, Result<(), String>),
    Launch {
        owner: Box<OwnerTurn>,
        text: String,
        reply: std::sync::mpsc::SyncSender<Result<(), String>>,
    },
}

type RootRecoveryDriveProbes =
    std::collections::HashMap<ChannelId, (Sender<RootRecoveryDriveEvent>, bool)>;

static ROOT_RECOVERY_DRIVE_PROBES: std::sync::LazyLock<Mutex<RootRecoveryDriveProbes>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) struct RootRecoveryDriveProbe {
    channel: ChannelId,
    created: Arc<std::sync::atomic::AtomicUsize>,
}

impl RootRecoveryDriveProbe {
    pub(crate) fn created(&self) -> usize {
        self.created.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for RootRecoveryDriveProbe {
    fn drop(&mut self) {
        ROOT_RECOVERY_DRIVE_PROBES
            .lock()
            .unwrap()
            .remove(&self.channel);
        SETTLEMENT_PROBES
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .remove(&self.channel.get());
    }
}

pub(crate) fn install_root_recovery_drive_probe(
    channel: ChannelId,
    intercept_launch: bool,
) -> (RootRecoveryDriveProbe, Receiver<RootRecoveryDriveEvent>) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let (settled, _) = std::sync::mpsc::channel();
    let created = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    assert!(
        SETTLEMENT_PROBES
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .insert(
                channel.get(),
                SettlementProbe {
                    settled,
                    created: created.clone(),
                },
            )
            .is_none()
    );
    assert!(
        ROOT_RECOVERY_DRIVE_PROBES
            .lock()
            .unwrap()
            .insert(channel, (sender, intercept_launch))
            .is_none()
    );
    (RootRecoveryDriveProbe { channel, created }, receiver)
}

pub(crate) fn observe_root_recovery_handoff(
    channel: u64,
    message: u64,
    result: &Result<(), InputRefusal>,
) {
    if let Some((sender, _)) = ROOT_RECOVERY_DRIVE_PROBES
        .lock()
        .unwrap()
        .get(&ChannelId::new(channel))
    {
        let _ = sender.send(RootRecoveryDriveEvent::Handoff(
            message,
            result.clone().map_err(String::from),
        ));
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
) -> Result<OwnerTurn, Result<(), InputRefusal>> {
    let probe = ROOT_RECOVERY_DRIVE_PROBES
        .lock()
        .unwrap()
        .get(&channel)
        .and_then(|(sender, intercept_launch)| intercept_launch.then(|| sender.clone()));
    if let Some(probe) = probe {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        if probe
            .send(RootRecoveryDriveEvent::Launch {
                owner: Box::new(owner),
                text: text.into(),
                reply,
            })
            .is_err()
        {
            return Err(Err("recovery launch observer closed".into()));
        }
        return Err(tokio::task::block_in_place(|| {
            let reply = result.recv_timeout(Duration::from_secs(60));
            reply
                .unwrap_or_else(|error| Err(error.to_string()))
                .map_err(InputRefusal::from)
        }));
    }
    let launch = ROOT_RECOVERY_LAUNCH.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.as_ref()
            .is_some_and(|(wanted, _)| *wanted == channel)
            .then(|| slot.take().unwrap().1)
    });
    match launch {
        Some(launch) => Err(launch(owner, text).map_err(InputRefusal::from)),
        None => Ok(owner),
    }
}
