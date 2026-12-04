use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::ENDING;

type Hook = Arc<dyn Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Point {
    Named(&'static str),
    #[cfg(test)]
    PassFinished(u64),
}

/// Hooks a scenario places at a named point of the end task.
static HOOKS: Mutex<Vec<(Point, Hook)>> = Mutex::new(Vec::new());

/// Runs every hook registered for `point`, in order.
pub(super) async fn hook(point: &'static str) {
    run_hooks(Point::Named(point)).await;
}

#[cfg(test)]
pub(super) async fn pass_finished(channel: u64) {
    run_hooks(Point::PassFinished(channel)).await;
}

async fn run_hooks(point: Point) {
    let hooks: Vec<Hook> = HOOKS
        .lock()
        .unwrap()
        .iter()
        .filter(|(at, _)| *at == point)
        .map(|(_, hook)| hook.clone())
        .collect();
    for run in hooks {
        run().await;
    }
}

pub fn on(
    point: &'static str,
    hook: impl Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync + 'static,
) {
    HOOKS
        .lock()
        .unwrap()
        .push((Point::Named(point), Arc::new(hook)));
}

/// `hook` at `point` until the guard drops, for a scenario outside this module.
pub fn on_while(
    point: &'static str,
    hook: impl Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync + 'static,
) -> Hooked {
    on(point, hook);
    Hooked(Point::Named(point))
}

#[cfg(test)]
pub(in crate::services::discord) fn on_pass_finished(
    channel: u64,
    finished: tokio::sync::mpsc::UnboundedSender<()>,
) -> Hooked {
    let point = Point::PassFinished(channel);
    HOOKS.lock().unwrap().push((
        point,
        Arc::new(move || {
            let _ = finished.send(());
            Box::pin(async {})
        }),
    ));
    Hooked(point)
}

pub struct Hooked(Point);

impl Drop for Hooked {
    fn drop(&mut self) {
        let point = self.0;
        HOOKS.lock().unwrap().retain(|(at, _)| *at != point);
    }
}

pub async fn settled_tasks() {
    let idle = wait(Duration::from_secs(30), || {
        ENDING.lock().unwrap().is_empty()
    })
    .await;
    assert!(idle, "the end task finished");
}
pub async fn wait(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    done()
}

pub const PRIOR: u64 = 4;

pub const CURRENT: u64 = 5;
