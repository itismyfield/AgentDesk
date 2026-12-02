//! Exercise lifecycle boundaries through the actual managed host, retaining its generation.
use super::*;
use crate::services::tui_o::channel_policy;
use crate::services::tui_o::writer::adoption::{LegacyEpoch, LegacyTurnIdentity};
use std::sync::atomic::AtomicBool;

struct Probe {
    delivered: Arc<Mutex<Vec<String>>>,
    initial: PathBuf,
    path: Mutex<PathBuf>,
    frontier: AtomicU64,
    live: AtomicBool,
    turn: Mutex<Option<LegacyTurnIdentity>>,
    bad_epoch: AtomicBool,
    reset: AtomicU64,
}
impl LegacyView for Probe {
    fn started(&self) -> bool {
        true
    }
    fn cursor(&self, _: &str) -> LegacyCursor {
        if !self.live.load(Ordering::SeqCst) {
            return LegacyCursor::NoPane;
        }
        let path = self.path.lock().unwrap().clone();
        LegacyCursor::Bound {
            offset: std::fs::metadata(&path).unwrap().len(),
            path,
        }
    }
    fn late_cursor(&self, tmux: &str) -> Result<LegacyCursor, String> {
        Ok(self.cursor(tmux))
    }
    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        Some(self.frontier.load(Ordering::SeqCst))
    }
    fn historical_frontier(
        &self,
        binding: &BindingEvent,
        _: Option<&LegacyTurnIdentity>,
        _: Option<&crate::services::tui_o::writer::adoption::LegacyDelivery>,
        eof: u64,
    ) -> Option<u64> {
        let source = crate::services::tui_o::writer::rotation::bound_source_for_test(binding)?;
        (source.path == self.initial
            && binding.execution_nonce == "binding-host"
            && !self.delivered.lock().unwrap().is_empty())
        .then_some(eof)
    }
    fn tail_running(&self, _: &str) -> bool {
        false
    }
    fn epoch(&self, _: u64) -> LegacyEpoch {
        LegacyEpoch {
            turn: self.turn.lock().unwrap().clone(),
            reset_incarnation: self.reset.load(Ordering::SeqCst),
            ..Default::default()
        }
    }
    fn late_epoch(&self, channel: u64) -> Result<LegacyEpoch, String> {
        if self.bad_epoch.load(Ordering::SeqCst) {
            Err("fixture epoch unavailable".into())
        } else {
            Ok(self.epoch(channel))
        }
    }
}
fn running(f: &Fixture) -> (Arc<Probe>, PathBuf) {
    let next = f.harness._runtime.path().join("running.jsonl");
    std::fs::write(&next, row("running", "current answer")).unwrap();
    let probe = Arc::new(Probe {
        delivered: f.old.clone(),
        initial: next.clone(),
        path: Mutex::new(next.clone()),
        frontier: AtomicU64::new(0),
        live: AtomicBool::new(true),
        turn: Mutex::new(Some((
            1,
            "fixture-start".into(),
            Some("binding-host".into()),
            Some(0),
            Some("fixture-turn".into()),
        ))),
        bad_epoch: AtomicBool::new(false),
        reset: AtomicU64::new(0),
    });
    *f.io.base.legacy.lock().unwrap() = Some(probe.clone());
    *f.io.base.custody.lock().unwrap() = Ok(Custody::Row);
    f.io.base.busy.store(true, Ordering::SeqCst);
    f.io.log.replace(vec![
        bound(1, source_id_for("prior", &f.path).unwrap()),
        bound(2, source_id_for("running", &next).unwrap()),
        audit(3),
    ]);
    (probe, next)
}
fn start_child(f: &Fixture) -> ManagedWriterHandle {
    let mut handles = start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership()
            .into_iter()
            .filter(|r| r.0 == CHANNEL)
            .collect(),
        || HostParts {
            io: f.io.clone(),
            runtime_root: Some(root(&f.harness)),
            gate: f.harness.gate.clone(),
            readiness: f.ready.clone(),
        },
    );
    assert_eq!(handles.len(), 1);
    handles.pop().unwrap()
}
async fn released(f: &Fixture, candidate: &channel_policy::Candidate) {
    spin().await;
    f.io.base.busy.store(false, Ordering::SeqCst);
    for _ in 0..12 {
        tokio::time::advance(Duration::from_secs(5)).await;
        spin().await;
        if candidate.peek() == Adoption::Released {
            break;
        }
    }
    assert_eq!(candidate.peek(), Adoption::Released);
}
async fn legacy_once(f: &Fixture) {
    assert_eq!(
        claim_then_send(Some(BodyClaim::new(CHANNEL, Some(ClaudeTui))), || async {
            f.old.lock().unwrap().push("current answer".into());
        })
        .await,
        Ok(BodySend::Sent(()))
    );
    assert_eq!(*f.old.lock().unwrap(), ["current answer"]);
    assert!(f.harness.port.posts().is_empty());
}
async fn ready(f: &Fixture) {
    assert!(
        drove_until(|| f.ready.accepts(CHANNEL)).await,
        "boundary did not activate O: {:?}",
        f.io.base.alarms.0.lock().unwrap()
    );
}

#[tokio::test(start_paused = true)]
async fn childheld_restart_busy_session_normalizes_again_without_o_claims() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::childheld_restart_busy_session_normalizes_again_without_o_claims"
    )) {
        return;
    }
    let f = Fixture::new(false);
    let (_first, old) = super::childheld::child_boot(&f);
    let (probe, path) = running(&f);
    let handle = start_child(&f);
    released(&f, &old).await;
    handle.stop_and_join().await.unwrap();
    let (_restart, new) = super::childheld::child_boot(&f);
    assert_eq!(new.peek(), Adoption::Deferred);
    f.io.base.busy.store(true, Ordering::SeqCst);
    let handle = start_child(&f);
    released(&f, &new).await;
    legacy_once(&f).await;
    append(&path, &closed());
    probe
        .frontier
        .store(std::fs::metadata(&path).unwrap().len(), Ordering::SeqCst);
    ready(&f).await;
    assert_eq!(new.peek(), Adoption::Committed);
    assert!(f.harness.port.posts().is_empty());
    handle.stop_and_join().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn childheld_boundary_survives_managed_host_stop_and_only_then_reoffers_boot() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::childheld_boundary_survives_managed_host_stop_and_only_then_reoffers_boot"
    )) {
        return;
    }
    let f = Fixture::new(false);
    let (_boot, candidate) = super::childheld::child_boot(&f);
    let (probe, path) = running(&f);
    let handle = start_child(&f);
    released(&f, &candidate).await;
    handle.stop_and_join().await.unwrap();
    assert!(!f.ready.is_hosted(CHANNEL));
    assert!(
        cutover::boot_ownership()
            .into_iter()
            .find(|r| r.0 == CHANNEL)
            .unwrap()
            .2
            .is_none()
    );
    legacy_once(&f).await;
    append(&path, &closed());
    probe
        .frontier
        .store(std::fs::metadata(&path).unwrap().len(), Ordering::SeqCst);
    for _ in 0..24 {
        tokio::time::advance(Duration::from_secs(5)).await;
        spin().await;
        if candidate.peek() == Adoption::Deferred {
            break;
        }
    }
    assert_eq!(
        candidate.peek(),
        Adoption::Deferred,
        "the run observer outlives its stopped host"
    );
    let handle = start_child(&f);
    ready(&f).await;
    append(&path, &row("after-reoffer", "new O answer"));
    polls(3).await;
    assert_eq!(f.harness.port.posts(), ["new O answer"]);
    assert_eq!(*f.old.lock().unwrap(), ["current answer"]);
    handle.stop_and_join().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn childheld_already_closed_answer_retries_after_legacy_delivery_without_new_bytes() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::childheld_already_closed_answer_retries_after_legacy_delivery_without_new_bytes"
    )) {
        return;
    }
    let f = Fixture::new(false);
    let (_boot, candidate) = super::childheld::child_boot(&f);
    let (probe, path) = running(&f);
    append(&path, &closed());
    let end = std::fs::metadata(&path).unwrap().len();
    let handle = start_child(&f);
    released(&f, &candidate).await;
    for _ in 0..4 {
        tokio::time::advance(Duration::from_secs(5)).await;
        spin().await;
    }
    assert_eq!(candidate.peek(), Adoption::Released);
    legacy_once(&f).await;
    probe.frontier.store(end, Ordering::SeqCst);
    ready(&f).await;
    append(&path, &row("after-delivery", "next O answer"));
    polls(3).await;
    assert_eq!(f.harness.port.posts(), ["next O answer"]);
    assert_eq!(*f.old.lock().unwrap(), ["current answer"]);
    handle.stop_and_join().await.unwrap();
}

struct DebtProbe {
    base: Arc<Probe>,
    old: PathBuf,
    ack: AtomicU64,
}
impl LegacyView for DebtProbe {
    fn started(&self) -> bool {
        true
    }
    fn cursor(&self, tmux: &str) -> LegacyCursor {
        self.base.cursor(tmux)
    }
    fn late_cursor(&self, tmux: &str) -> Result<LegacyCursor, String> {
        self.base.late_cursor(tmux)
    }
    fn frontier(&self, channel: u64, tmux: &str, eof: u64) -> Option<u64> {
        self.base.frontier(channel, tmux, eof)
    }
    fn historical_frontier(
        &self,
        binding: &BindingEvent,
        _: Option<&LegacyTurnIdentity>,
        _: Option<&crate::services::tui_o::writer::adoption::LegacyDelivery>,
        _eof: u64,
    ) -> Option<u64> {
        let source = crate::services::tui_o::writer::rotation::bound_source_for_test(binding)?;
        (source.path == self.old
            && binding.execution_nonce == "binding-host"
            && self.ack.load(Ordering::SeqCst) != 0)
            .then_some(self.ack.load(Ordering::SeqCst))
    }
    fn tail_running(&self, _: &str) -> bool {
        false
    }
    fn epoch(&self, channel: u64) -> LegacyEpoch {
        self.base.epoch(channel)
    }
}
async fn drove_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !done() && std::time::Instant::now() < deadline {
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        spin().await;
    }
    done()
}

