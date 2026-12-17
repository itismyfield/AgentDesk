// A test adopts only inside this scope; any other test keeps the channel unadopted.
tokio::task_local! {
    pub static ADOPTS: bool;
    pub static DEFAULT_ADOPTION: ();
    pub static BEFORE_RESUME: std::cell::RefCell<Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>>;
}
