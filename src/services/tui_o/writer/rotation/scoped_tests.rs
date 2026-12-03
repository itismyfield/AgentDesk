use super::*;
use std::io::Write;

struct EmptyLog;

impl BindingEvents for EmptyLog {
    fn binding_events_since(&self, _: u64, _: u64) -> Result<Vec<BindingEvent>, String> {
        Ok(Vec::new())
    }

    fn subscribe(&self, _: u64) -> watch::Receiver<u64> {
        watch::channel(0).1
    }
}

fn capture(path: &std::path::Path) -> (SourceId, SourceCapture) {
    let (dev, ino) =
        crate::services::tui_o::shadow::capture::file_identity(&std::fs::metadata(path).unwrap());
    let source = SourceId {
        session_id: "scoped-partial".into(),
        path: path.into(),
        dev,
        ino,
    };
    let capture = SourceCapture::open(source.clone(), 0).unwrap();
    (source, capture)
}

#[cfg(unix)]
mod contracts {
    use super::*;
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::store::rotation::{CHECKPOINT_FILE, HotCandidate};
    use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
    use crate::services::tui_o::writer::{PostOutcome, SeenMessage};

    struct NoIo;
    impl DiscordPort for NoIo {
        fn bot_id(&self) -> u64 {
            1
        }
        fn post(
            &self,
            _: u64,
            _: String,
        ) -> impl std::future::Future<Output = PostOutcome> + Send + 'static {
            std::future::poll_fn(|_| panic!("no POST before source rejection"))
        }
        async fn history_after(&self, _: u64, _: u64) -> Result<Vec<SeenMessage>, String> {
            panic!("no history before source rejection")
        }
        async fn message(&self, _: u64, _: u64) -> Result<Option<SeenMessage>, String> {
            panic!("no message read before source rejection")
        }
    }
    impl DeliveryLease for NoIo {
        type Held = ();
        fn try_acquire(&self, _: u64, _: u64) -> Option<()> {
            panic!("no lease before source rejection")
        }
    }
    impl AlarmSink for NoIo {
        fn raise(&self, _: u64, _: WriterAlarm) {
            panic!("source rejection must not stop or mutate the writer")
        }
    }

    struct Fixture {
        root: tempfile::TempDir,
        store: ChannelStore,
        old: SourceId,
    }
    impl Fixture {
        fn new(checkpoint: bool) -> Self {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("old.jsonl");
            std::fs::write(&path, b"old source must stay unread\n").unwrap();
            let (old, _) = capture(&path);
            let disk = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
                .unwrap()
                .unwrap();
            let era = disk
                .begin_fixture_era(&[29], Utc::now(), |channel| {
                    Ok(Initialized {
                        policy_parent: None,
                        channel,
                        sources: Vec::new(),
                        initial_anchor: 0,
                        build_digest: "scoped-contract".into(),
                        at: Utc::now(),
                    })
                })
                .unwrap();
            let mut store = disk.open_channel(&era, 29).unwrap().unwrap();
            store.attach_source(&old).unwrap();
            if checkpoint {
                store.set_binding_checkpoint(1).unwrap();
            }
            Self { root, store, old }
        }
        fn checkpoint(&self) -> std::path::PathBuf {
            self.root.path().join("o_store/29").join(CHECKPOINT_FILE)
        }
        fn sources(&self) -> Sources<EmptyLog> {
            let suspension = super::super::super::super::suspension::Suspension::default();
            suspension.extend("current-nonce".into(), [self.old.clone()]);
            Sources::new(29, ShadowProvider::Codex, Arc::new(EmptyLog)).with_suspension(suspension)
        }
        fn new_source(&self) -> SourceId {
            SourceId {
                session_id: "current".into(),
                path: self.root.path().join("never-open-new.jsonl"),
                dev: self.old.dev,
                ino: self.old.ino + 1,
            }
        }
    }

    #[test]
    fn suspended_resume_never_opens_an_old_native_reader() {
        let fixture = Fixture::new(true);
        let mut sources = fixture.sources();
        let old = fixture.old.clone();
        let before = fixture.store.cursor(&old).unwrap().clone();
        let io = crate::services::codex::actual_submit_tests::source_io::Watch::start(&old.path);
        let mut writer = ChannelWriter::new(
            fixture.store,
            Arc::new(OwnershipGate::default()),
            Arc::new(NoIo),
            NoIo,
            NoIo,
        );
        let mut deriver = UnitDeriver::new(29, ShadowProvider::Codex);
        let mut owed = std::collections::VecDeque::new();
        sources
            .resume(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        assert!(
            sources.readers.is_empty(),
            "a suspended source acquired a reader"
        );
        assert!(owed.is_empty());
        assert_eq!(writer.store().cursor(&old), Some(&before));
        assert_eq!(io.stats(), Default::default());
    }
}
