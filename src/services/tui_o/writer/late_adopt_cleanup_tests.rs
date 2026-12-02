//! Lifecycle cleanup through the production managed-host entry, including an unpolled future.

use super::late_host::{Legacy, closed, seed};
use super::*;
use crate::services::tui_o::writer::activation::test_hook::{self, Step};
use crate::services::tui_o::writer::host::{ManagedWriterHandle, start_managed};
use std::sync::atomic::AtomicU64;
use std::time::Duration;

struct Fixture {
    harness: Harness,
    path: PathBuf,
    io: Arc<TestIo>,
    legacy: Arc<Legacy>,
    ready: Arc<Readiness>,
    _boot: test_override::ChannelsGuard,
}

impl Fixture {
    fn new() -> Self {
        let (harness, path) = fresh(|_| Vec::new());
        harness.gate.acquired();
        let boot = seed(&harness, false);
        let io = TestIo::over(&harness);
        io.late_enabled.store(true, Ordering::SeqCst);
        let legacy = Arc::new(Legacy {
            path: path.clone(),
            frontier: AtomicU64::new(0),
        });
        *io.legacy.lock().unwrap() = Some(legacy.clone());
        Self {
            harness,
            path,
            io,
            legacy,
            ready: Arc::default(),
            _boot: boot,
        }
    }

    fn start_with(&self, runtime_root: Option<PathBuf>) -> Vec<ManagedWriterHandle> {
        p5::set_test_root(Some(self.harness._runtime.path()));
        start_managed(
            ShadowProvider::Claude,
            true,
            cutover::boot_ownership(),
            || HostParts {
                io: self.io.clone(),
                runtime_root,
                gate: self.harness.gate.clone(),
                readiness: self.ready.clone(),
            },
        )
    }

    fn start(&self) -> ManagedWriterHandle {
        let mut handles = self.start_with(Some(root(&self.harness)));
        assert_eq!(handles.len(), 1);
        handles.pop().unwrap()
    }

    fn bind_delivered(&self) -> u64 {
        append(
            &self.path,
            &row("cleanup-old", "cleanup old delivered payload"),
        );
        append(&self.path, &closed());
        let end = std::fs::metadata(&self.path).unwrap().len();
        self.legacy.frontier.store(end, Ordering::SeqCst);
        let source = source_id_for("s1", &self.path).unwrap();
        p5_log(self.harness._runtime.path(), CHANNEL, &startup(source));
        end
    }

    async fn first_facts(&self) {
        for _ in 0..32 {
            tokio::task::yield_now().await;
            if self.io.calls().contains(&("facts", CHANNEL)) {
                return;
            }
        }
        panic!("the actual host never polled activation facts");
    }

    async fn adopted_and_posts_new_once(&self, end: u64) {
        for _ in 0..18 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            tokio::task::yield_now().await;
            if self.ready.accepts(CHANNEL) {
                break;
            }
        }
        assert!(
            self.ready.accepts(CHANNEL),
            "actual host did not become ready"
        );
        assert_eq!(adoption(CHANNEL), Adoption::Committed);
        assert_eq!(
            self.harness
                .store
                .read_init(CHANNEL)
                .unwrap()
                .unwrap()
                .sources[0]
                .delivery_start,
            end
        );
        assert!(
            self.harness.port.posts().is_empty(),
            "old payload was reposted"
        );
        append(
            &self.path,
            &row("cleanup-new", "cleanup unique new payload"),
        );
        polls(3).await;
        assert_eq!(self.harness.port.posts(), ["cleanup unique new payload"]);
    }

    fn assert_no_publication(&self) {
        assert_eq!(self.harness.store.read_init(CHANNEL).unwrap(), None);
        assert!(self.harness.port.posts().is_empty());
        assert!(!self.ready.accepts(CHANNEL));
    }
}

#[tokio::test(start_paused = true)]
async fn cleanup_duplicate_claim_preserves_original_then_same_generation_posts_once() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::cleanup_duplicate_claim_preserves_original_then_same_generation_posts_once"
    )) {
        return;
    }
    let f = Fixture::new();
    let handle = f.start();
    let generation = handle.generation();
    assert!(f.start_with(Some(root(&f.harness))).is_empty());
    assert_eq!(adoption(CHANNEL), Adoption::Deferred);
    let end = f.bind_delivered();
    f.adopted_and_posts_new_once(end).await;
    assert_eq!(handle.generation(), generation);
    handle.stop_and_join().await.unwrap();
    assert!(!f.ready.is_hosted(CHANNEL));
    assert_eq!(adoption(CHANNEL), Adoption::Committed);
}
