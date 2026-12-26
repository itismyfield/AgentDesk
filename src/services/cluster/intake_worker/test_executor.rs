use std::cell::RefCell;

thread_local! {
    pub static RUNS: RefCell<Option<Vec<u64>>> = const { RefCell::new(None) };
    pub static FAIL: RefCell<bool> = const { RefCell::new(false) };
    static CHECKPOINT: RefCell<Option<CheckpointHook>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checkpoint {
    ClaimSelected,
    AfterClaim,
    PreAccept,
    Spawned,
    FinalDb,
    FinalDbDone,
}
type CheckpointHook = Box<dyn FnMut(Checkpoint) -> futures::future::BoxFuture<'static, ()>>;
pub struct Hook;
pub fn hook(callback: CheckpointHook) -> Hook {
    CHECKPOINT.with(|slot| {
        assert!(slot.borrow().is_none());
        *slot.borrow_mut() = Some(callback);
    });
    Hook
}
impl Drop for Hook {
    fn drop(&mut self) {
        CHECKPOINT.with(|slot| *slot.borrow_mut() = None);
    }
}
pub(super) async fn checkpoint(point: Checkpoint) {
    let pending = CHECKPOINT.with(|slot| slot.borrow_mut().as_mut().map(|hook| hook(point)));
    if let Some(pending) = pending {
        pending.await;
    }
}
pub(crate) async fn claim_selected() {
    checkpoint(Checkpoint::ClaimSelected).await;
}

pub async fn has_pending_worker_candidate(
    pool: &sqlx::PgPool,
    target: &str,
    provider: &str,
) -> Result<bool, sqlx::Error> {
    super::has_pending_worker_candidate(pool, target, provider).await
}

pub async fn wait_for_intake_work(
    wakeup: impl std::future::Future<Output = ()>,
    cancelled: &(dyn Fn() -> bool + Sync),
    cancel_interval: std::time::Duration,
    sleep_for: std::time::Duration,
) {
    super::wait_for_intake_work(wakeup, cancelled, cancel_interval, sleep_for).await;
}

pub fn request(row: &super::IntakeOutboxRow) -> super::IntakeRequest {
    super::intake_request_from_row(row).unwrap()
}

pub fn fail_execution() {
    FAIL.with(|fail| *fail.borrow_mut() = true);
}

pub struct Recorder;

pub fn record() -> Recorder {
    RUNS.with(|runs| *runs.borrow_mut() = Some(Vec::new()));
    Recorder
}

impl Recorder {
    pub fn channels(&self) -> Vec<u64> {
        RUNS.with(|runs| runs.borrow().clone().unwrap_or_default())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        RUNS.with(|runs| *runs.borrow_mut() = None);
        FAIL.with(|fail| *fail.borrow_mut() = false);
    }
}
