use super::{IntakeOrigin, IntakeSubmission};
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::cluster::intake_turn::IntakeExecution;
use crate::services::discord::Error;
use crate::services::discord::router::message_handler::{IntakeDeps, IntakeRequest};
use crate::services::provider::ProviderKind;
use std::sync::Arc;

pub(in crate::services::discord) use super::custody_notice_delay::set_for_test as set_custody_notice_after;

type Preflight = Box<dyn FnMut(&IntakeSubmission) -> futures::future::BoxFuture<'static, ()>>;
type Local = Box<dyn FnMut(&IntakeSubmission) -> Result<IntakeExecution, Error>>;

type TurnStart = (u64, u64, bool);

thread_local! {
    static PREFLIGHT: std::cell::RefCell<Option<Preflight>> = const { std::cell::RefCell::new(None) };
    static STARTED: std::cell::RefCell<Option<tokio::sync::mpsc::UnboundedSender<TurnStart>>> = const { std::cell::RefCell::new(None) };
    static FINAL: std::cell::RefCell<Option<Local>> = const { std::cell::RefCell::new(None) };
}

struct Hooks;
impl Drop for Hooks {
    fn drop(&mut self) {
        PREFLIGHT.with(|slot| *slot.borrow_mut() = None);
        STARTED.with(|slot| *slot.borrow_mut() = None);
        FINAL.with(|slot| *slot.borrow_mut() = None);
    }
}

struct PreflightPause;
impl Drop for PreflightPause {
    fn drop(&mut self) {
        PREFLIGHT.with(|slot| *slot.borrow_mut() = None);
    }
}

struct FinalOverride(Option<Local>);
impl Drop for FinalOverride {
    fn drop(&mut self) {
        FINAL.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

pub(super) async fn after_preflight(submission: &IntakeSubmission) {
    let future = PREFLIGHT.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map(|callback| callback(submission))
    });
    if let Some(future) = future {
        future.await;
    }
}

#[cfg(test)]
pub(in crate::services::discord) fn observe_turn_starts()
-> tokio::sync::mpsc::UnboundedReceiver<TurnStart> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    STARTED.with(|slot| assert!(slot.borrow_mut().replace(tx).is_none()));
    rx
}

#[cfg(test)]
pub(in crate::services::discord::router) fn dispatched(
    channel: u64,
    message: u64,
    owned: bool,
) -> bool {
    STARTED.with(|slot| {
        slot.borrow().as_ref().is_some_and(|tx| {
            tx.send((channel, message, owned)).unwrap();
            true
        })
    })
}

pub(super) fn final_local(submission: &IntakeSubmission) -> Option<Result<IntakeExecution, Error>> {
    if STARTED.with(|slot| slot.borrow().is_some()) {
        return None;
    }
    FINAL.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map(|callback| callback(submission))
    })
}

pub(in crate::services::discord::router) fn install_final_local_probe(
    callback: impl FnMut(&IntakeSubmission) -> Result<IntakeExecution, Error> + 'static,
) -> impl Drop {
    assert!(
        FINAL
            .with(|slot| slot.borrow_mut().replace(Box::new(callback)))
            .is_none()
    );
    Hooks
}

fn override_final_local_probe(
    callback: impl FnMut(&IntakeSubmission) -> Result<IntakeExecution, Error> + 'static,
) -> impl Drop {
    FinalOverride(FINAL.with(|slot| slot.borrow_mut().replace(Box::new(callback))))
}

fn live_submission(
    provider: ProviderKind,
    request: IntakeRequest,
    uploads: PendingUploads,
) -> IntakeSubmission {
    IntakeSubmission {
        provider,
        request,
        origin: IntakeOrigin::LiveMessage,
        has_nonportable_uploads: uploads.iter().any(|upload| upload.is_local()),
        attachments: Vec::new(),
        preloaded_uploads: uploads,
        owner: None,
    }
}

pub(in crate::services::discord) fn boot_input_effect_probe_for_tests(
    effects: Arc<std::sync::atomic::AtomicUsize>,
    completed: Arc<tokio::sync::Notify>,
) -> impl Drop {
    install_final_local_probe(move |_| {
        effects.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        completed.notify_one();
        Ok(IntakeExecution::Executed)
    })
}

pub(in crate::services::discord) async fn dispatch_boot_live_for_tests(
    deps: &IntakeDeps<'_>,
    request: IntakeRequest,
    checkpoint: impl FnOnce() + Send,
) -> Result<(), Error> {
    dispatch_boot_with_provider_for_tests(deps, ProviderKind::Claude, request, checkpoint).await
}

pub(in crate::services::discord) async fn dispatch_boot_with_provider_for_tests(
    deps: &IntakeDeps<'_>,
    provider: ProviderKind,
    request: IntakeRequest,
    checkpoint: impl FnOnce() + Send,
) -> Result<(), Error> {
    let submission = live_submission(provider, request, Vec::new());
    super::dispatch_live_text_intake(deps, submission, Box::new(checkpoint)).await
}

pub(in crate::services::discord) fn pause_boot_preflight_for_tests(
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Semaphore>,
) -> impl Drop {
    let mut first = true;
    let hook: Preflight = Box::new(move |_| {
        let pause = std::mem::take(&mut first);
        let (entered, release) = (entered.clone(), release.clone());
        Box::pin(async move {
            if pause {
                entered.notify_one();
                release.acquire_owned().await.unwrap().forget();
            }
        })
    });
    assert!(
        PREFLIGHT
            .with(|slot| slot.borrow_mut().replace(hook))
            .is_none()
    );
    PreflightPause
}

pub(in crate::services::discord) fn override_boot_effect_for_tests(
    mut callback: impl FnMut(&IntakeRequest) -> Result<IntakeExecution, Error> + 'static,
) -> impl Drop {
    override_final_local_probe(move |submission| callback(&submission.request))
}

pub(in crate::services::discord) async fn dispatch_boot_gate_for_tests(
    deps: &IntakeDeps<'_>,
    request: IntakeRequest,
    checkpoint: impl FnOnce() + Send,
) -> Result<(), Error> {
    let submission = live_submission(ProviderKind::Claude, request, Vec::new());
    super::dispatch_live_text_intake(deps, submission, Box::new(checkpoint)).await
}

pub(in crate::services::discord) async fn dispatch_boot_payload_for_tests(
    deps: &IntakeDeps<'_>,
    request: IntakeRequest,
    uploads: PendingUploads,
    checkpoint: impl FnOnce() + Send,
) -> Result<(), Error> {
    let submission = live_submission(ProviderKind::Claude, request, uploads);
    super::dispatch_live_text_intake(deps, submission, Box::new(checkpoint)).await
}

pub(in crate::services::discord) fn override_boot_payload_for_tests(
    mut callback: impl FnMut(&IntakeRequest, &PendingUploads) -> Result<IntakeExecution, Error>
    + 'static,
) -> impl Drop {
    override_final_local_probe(move |submission| {
        callback(&submission.request, &submission.preloaded_uploads)
    })
}
