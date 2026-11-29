static AFTER_IDENTITY_PROBE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<()>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

struct IdentityProbeRegistration(String);

impl Drop for IdentityProbeRegistration {
    fn drop(&mut self) {
        AFTER_IDENTITY_PROBE.lock().unwrap().remove(&self.0);
    }
}

pub(crate) fn identity_probe_rendezvous(session: &str) -> impl std::future::Future<Output = ()> {
    let (signal, observed) = tokio::sync::oneshot::channel();
    assert!(
        AFTER_IDENTITY_PROBE
            .lock()
            .unwrap()
            .insert(session.to_owned(), signal)
            .is_none()
    );
    let registration = IdentityProbeRegistration(session.to_owned());
    async move {
        let _registration = registration;
        observed
            .await
            .expect("the stop finished its identity probe");
    }
}

pub(super) fn after_identity_probe(session: &str) {
    let signal = AFTER_IDENTITY_PROBE.lock().unwrap().remove(session);
    if let Some(signal) = signal {
        let _ = signal.send(());
    }
}

type OwnerProbe = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

thread_local! {
    pub(crate) static AFTER_BRIDGE_PROBE: std::cell::RefCell<Option<OwnerProbe>> = const { std::cell::RefCell::new(None) };
    pub(crate) static AFTER_TOKEN_PROBE: std::cell::RefCell<Option<OwnerProbe>> = const { std::cell::RefCell::new(None) };
}

pub(super) async fn after_bridge_probe() {
    let step = AFTER_BRIDGE_PROBE.with_borrow_mut(Option::take);
    if let Some(step) = step {
        step.await;
    }
}

pub(super) async fn after_token_probe() {
    let step = AFTER_TOKEN_PROBE.with_borrow_mut(Option::take);
    if let Some(step) = step {
        step.await;
    }
}
