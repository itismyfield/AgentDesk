// A test adopts only inside this scope; any other test keeps the channel unadopted.
tokio::task_local! {
    pub static ADOPTS: bool;
    pub static DEFAULT_ADOPTION: ();
    pub static BEFORE_RESUME: std::cell::RefCell<Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>>;
}

pub(super) fn adoption_override() -> Option<bool> {
    match ADOPTS.try_with(|enabled| *enabled) {
        Ok(enabled) => Some(enabled),
        Err(_) if DEFAULT_ADOPTION.try_with(|_| ()).is_ok() => None,
        Err(_) => Some(false),
    }
}
