tokio::task_local! {
    pub static RECORD_REGISTRY_LOCK:
        (std::path::PathBuf, std::sync::Arc<std::sync::atomic::AtomicBool>);
}

tokio::task_local! {
    pub static HOLD_SETTLEMENT_LOCK: std::fs::File;
    pub static BEFORE_SETTLEMENT_READ: Box<dyn Fn() + Send + Sync>;
}

pub fn before_settlement_read() {
    let _ = HOLD_SETTLEMENT_LOCK.try_with(|lock| lock.try_lock().unwrap());
    let _ = BEFORE_SETTLEMENT_READ.try_with(|hook| hook());
}

pub(super) fn lock_registry() -> Option<std::fs::File> {
    RECORD_REGISTRY_LOCK
        .try_with(|(path, entered)| {
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path.with_extension("lock"))
                .unwrap();
            lock.try_lock().unwrap();
            entered.store(true, std::sync::atomic::Ordering::SeqCst);
            lock
        })
        .ok()
}
