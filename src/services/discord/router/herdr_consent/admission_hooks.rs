use super::*;

type Preflight = Box<dyn FnMut(&IntakeSubmission) -> futures::future::BoxFuture<'static, ()>>;
type Local = Box<
    dyn FnMut(
        &IntakeSubmission,
    ) -> Result<crate::services::cluster::intake_turn::IntakeExecution, Error>,
>;
thread_local! {
    static PREFLIGHT: std::cell::RefCell<Option<Preflight>> = const { std::cell::RefCell::new(None) };
    pub(super) static FINAL: std::cell::RefCell<Option<Local>> = const { std::cell::RefCell::new(None) };
}
pub(super) struct Hooks;
impl Drop for Hooks {
    fn drop(&mut self) {
        PREFLIGHT.with(|slot| *slot.borrow_mut() = None);
        FINAL.with(|slot| *slot.borrow_mut() = None);
    }
}
pub(in crate::services::discord::router) async fn after_preflight(submission: &IntakeSubmission) {
    let future = PREFLIGHT.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map(|callback| callback(submission))
    });
    if let Some(future) = future {
        future.await;
    }
}
pub(in crate::services::discord::router) fn final_local(
    submission: &IntakeSubmission,
) -> Option<Result<crate::services::cluster::intake_turn::IntakeExecution, Error>> {
    FINAL.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map(|callback| callback(submission))
    })
}

pub(in crate::services::discord::router) fn install_final_local_probe(
    callback: impl FnMut(
        &IntakeSubmission,
    ) -> Result<crate::services::cluster::intake_turn::IntakeExecution, Error>
    + 'static,
) -> impl Drop {
    assert!(
        FINAL
            .with(|slot| slot.borrow_mut().replace(Box::new(callback)))
            .is_none()
    );
    Hooks
}

struct BootPreflightProbe;
impl Drop for BootPreflightProbe {
    fn drop(&mut self) {
        PREFLIGHT.with(|slot| *slot.borrow_mut() = None);
    }
}

pub(in crate::services::discord::router) fn install_boot_preflight_pause(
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
    BootPreflightProbe
}

struct FinalOverride(Option<Local>);
impl Drop for FinalOverride {
    fn drop(&mut self) {
        FINAL.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

pub(in crate::services::discord::router) fn override_final_local_probe(
    callback: impl FnMut(
        &IntakeSubmission,
    ) -> Result<crate::services::cluster::intake_turn::IntakeExecution, Error>
    + 'static,
) -> impl Drop {
    FinalOverride(FINAL.with(|slot| slot.borrow_mut().replace(Box::new(callback))))
}
