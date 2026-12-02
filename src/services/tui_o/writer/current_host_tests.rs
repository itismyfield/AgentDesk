//! Current-source safety through retained cursors, real resume, and the actor's ready boundary.
use super::*;
use crate::services::tui_o::shadow::capture::SourceCapture;
use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource, MAX_READ_BYTES};
use crate::services::tui_o::writer::actor::{Owing, spawn_projecting};
use crate::services::tui_o::writer::binding::{BindingCause, BindingTarget};
use crate::services::tui_o::writer::pieces::UnitDeriver;
use crate::services::tui_o::writer::rotation::Sources;
use std::collections::{BTreeMap, VecDeque};

struct View {
    h: Harness,
    ids: [SourceId; 3],
    log: Arc<FakeBindings>,
}

impl View {
    fn new() -> Self {
        let (h, _, a) = switched_over(b"");
        let make = |session: &str| {
            let path = h._runtime.path().join(format!("{session}.jsonl"));
            std::fs::write(&path, b"").unwrap();
            source_id_for(session, &path).unwrap()
        };
        let ids = [a, make("b"), make("c")];
        // Keep a nonempty raw spool whose excluded record cannot manufacture an answer.
        append(
            &ids[0].path,
            b"{\"type\":\"progress\",\"uuid\":\"retained-evidence\"}\n",
        );
        let mut capture = SourceCapture::open(ids[0].clone(), 0).unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
            panic!("raw evidence must be captured")
        };
        h.channel()
            .append_spool(&batch, &capture.prefix_hash())
            .unwrap();
        h.gate.acquired();
        Self {
            h,
            ids,
            log: Arc::new(FakeBindings::new()),
        }
    }

    fn bind(&self, seq: u64, old: Option<usize>, new: usize) {
        self.log.commit(bound(
            seq,
            old.map(|i| &self.ids[i]),
            BindingTarget::Source(self.ids[new].clone()),
            BindingCause::Startup,
            None,
        ));
    }

    fn attach(&self, index: usize, seq: Option<u64>) {
        let mut store = self.h.channel();
        store.attach_source(&self.ids[index]).unwrap();
        if let Some(seq) = seq {
            let mut rotation = store.rotation().unwrap();
            rotation.links.insert(
                source_key(&self.ids[index]),
                SourceLink {
                    source: self.ids[index].clone(),
                    seq,
                    parent: None,
                    hot_candidate: None,
                    committed_at: Utc::now(),
                    boundary: Boundary::Owed { from: 0 },
                },
            );
            store.write_rotation(&rotation).unwrap();
        }
    }

    fn checkpoint(&self, seq: u64) {
        self.h.channel().set_binding_checkpoint(seq).unwrap();
    }

    fn resume(&self, absent: bool) -> (Sources<FakeBindings>, Result<(), WriterAlarm>) {
        let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, self.log.clone())
            .with_producer_absent(absent);
        let result = sources.resume(
            &mut self.h.writer(),
            &mut UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
            &mut VecDeque::new(),
        );
        (sources, result)
    }

    fn evidence(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn visit(path: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(&path, files);
                } else {
                    files.insert(path.clone(), std::fs::read(path).unwrap());
                }
            }
        }
        let base = self
            .h
            ._runtime
            .path()
            .join("o_store")
            .join(CHANNEL.to_string());
        let mut files = BTreeMap::new();
        for directory in ["cursor", "spool"] {
            visit(&base.join(directory), &mut files);
        }
        assert!(
            files
                .values()
                .any(|bytes| bytes.windows(17).any(|part| part == b"retained-evidence"))
        );
        files
    }
}

fn actor(view: &View, absent: bool) -> (watch::Sender<bool>, watch::Receiver<bool>, Actor, Raised) {
    let alarms = Raised::default();
    let writer = ChannelWriter::new(
        view.h.channel(),
        view.h.gate.clone(),
        view.h.port.clone(),
        view.h.lease.clone(),
        alarms.clone(),
    );
    let (stop, stopped) = watch::channel(false);
    let (resumed, ready) = watch::channel(false);
    let config = WriterConfig {
        enabled: true,
        producer_absent: absent,
    };
    let task = spawn_projecting(
        &config,
        None,
        writer,
        ShadowProvider::Claude,
        view.log.clone(),
        (stopped, resumed, watch::channel(None).0, Owing::default()),
    )
    .unwrap();
    (stop, ready, task, alarms)
}

async fn until(reason: &str, predicate: impl Fn() -> bool) {
    for _ in 0..120 {
        if predicate() {
            return;
        }
        polls(1).await;
        tokio::task::yield_now().await;
    }
    assert!(predicate(), "{reason}");
}

#[tokio::test(start_paused = true)]
async fn unreadable_or_gapped_log_requires_absence() {
    if !child_case(concat!(
        module_path!(),
        "::unreadable_or_gapped_log_requires_absence"
    )) {
        return;
    }
    for (failed, absent) in [(true, false), (true, true), (false, false), (false, true)] {
        let view = View::new();
        view.bind(1, None, 0);
        view.bind(3, None, 1);
        view.attach(1, Some(3));
        view.checkpoint(1);
        if failed {
            view.log.fail(Some("fixture log outage"));
        }
        std::fs::remove_file(&view.ids[0].path).unwrap();
        let (sources, result) = view.resume(absent);
        assert_eq!(
            result.is_ok(),
            absent,
            "failed={failed}, absent={absent}, {result:?}"
        );
        assert_eq!(sources.is_parked(&view.ids[0]), absent);
    }
}

#[tokio::test(start_paused = true)]
async fn parked_source_refined_within_resume_view_halts_before_ready() {
    if !child_case(concat!(
        module_path!(),
        "::parked_source_refined_within_resume_view_halts_before_ready"
    )) {
        return;
    }
    let view = View::new();
    view.bind(1, None, 0);
    let mut hot = bound(
        2,
        Some(&view.ids[0]),
        BindingTarget::Source(view.ids[1].clone()),
        BindingCause::Unknown,
        None,
    );
    hot.tmux_session = "refinement-pane".into();
    hot.execution_nonce = "refinement-execution".into();
    view.log.commit(hot);
    let mut explicit = bound(
        3,
        Some(&view.ids[1]),
        BindingTarget::Source(view.ids[1].clone()),
        BindingCause::Startup,
        None,
    );
    explicit.tmux_session = "refinement-pane".into();
    explicit.execution_nonce = "refinement-execution".into();
    view.log.commit(explicit);
    view.attach(1, None);
    let mut store = view.h.channel();
    let mut rotation = store.rotation().unwrap();
    rotation.links.insert(
        source_key(&view.ids[1]),
        SourceLink {
            source: view.ids[1].clone(),
            seq: 2,
            parent: None,
            committed_at: Utc::now(),
            boundary: Boundary::Pending {
                candidates: vec![0],
            },
            hot_candidate: Some(crate::services::tui_o::store::rotation::HotCandidate {
                channel: CHANNEL,
                pane: "refinement-pane".into(),
                nonce: "refinement-execution".into(),
                parent: view.ids[0].clone(),
            }),
        },
    );
    rotation.successors.insert(
        source_key(&view.ids[0]),
        Successor {
            source: view.ids[1].clone(),
            seq: Some(2),
            tmux_session: Some("refinement-pane".into()),
            drain_to: Some(store.cursor(&view.ids[0]).unwrap().captured_through),
            proof: None,
        },
    );
    store.write_rotation(&rotation).unwrap();
    drop(store);
    view.checkpoint(2);
    std::fs::remove_file(&view.ids[1].path).unwrap();
    let evidence = view.evidence();
    let (sources, result) = view.resume(true);
    result.expect(
        "a missing current source with no unsealed body may park before explicit refinement",
    );
    assert!(sources.is_parked(&view.ids[1]));
    let (stop, ready, task, alarms) = actor(&view, true);
    until(
        "refinement of a parked reader inside the observed tail must halt",
        || task.is_finished(),
    )
    .await;
    assert!(
        !*ready.borrow(),
        "a changed boundary needs a fresh resume before ready"
    );
    assert!(!alarms.halted().is_empty());
    assert!(
        !alarms
            .1
            .lock()
            .unwrap()
            .iter()
            .any(|(_, state)| *state == "cleared")
    );
    let rotation = view.h.channel().rotation().unwrap();
    let link = rotation.link(&view.ids[1]).unwrap();
    assert_eq!(
        link.seq, 3,
        "the explicit bind must really have refined the provisional link"
    );
    assert!(link.hot_candidate.is_none());
    assert_eq!(link.boundary, Boundary::Owed { from: 0 });
    assert_eq!(view.h.channel().binding_checkpoint().unwrap(), Some(2));
    assert_eq!(view.evidence(), evidence);
    assert!(task.await.unwrap().is_some());
    drop(stop);
}
