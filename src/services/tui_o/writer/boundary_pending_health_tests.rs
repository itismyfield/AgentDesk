use super::*;
use crate::services::tui_o::alarm::{AlarmHealth, AlarmRouter};
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::store::rotation::{Boundary, SourceLink};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::binding::{
    BindingCause, BindingEvent, BindingEvents, BindingEvidence, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::rotation::Sources;
use crate::services::tui_o::writer::suspension::Suspension;
use sha2::Digest;

struct Bindings {
    event: BindingEvent,
    failed: AtomicBool,
    notice: tokio::sync::watch::Sender<u64>,
}

impl BindingEvents for Bindings {
    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        assert_eq!(channel, CHANNEL);
        if self.failed.load(Ordering::SeqCst) {
            return Err("fixture binding log unavailable".into());
        }
        Ok((self.event.seq > after)
            .then(|| self.event.clone())
            .into_iter()
            .collect())
    }

    fn subscribe(&self, channel: u64) -> tokio::sync::watch::Receiver<u64> {
        assert_eq!(channel, CHANNEL);
        self.notice.subscribe()
    }
}

type HealthWriter = ChannelWriter<FakePort, Arc<FakeLease>, Arc<AlarmRouter>>;

fn fixture() -> (Harness, [SourceId; 2], Arc<Bindings>) {
    let mut ids = Vec::new();
    let harness = Harness::build(|root| {
        (0..2)
            .map(|index| {
                let path = root.join(format!("pending-{index}.jsonl"));
                std::fs::write(&path, b"").unwrap();
                let source_id = source_id_for(&format!("pending-{index}"), &path).unwrap();
                ids.push(source_id.clone());
                InitSource {
                    source_id,
                    delivery_start: 0,
                    prefix_hash: hex::encode(sha2::Sha256::digest(b"")),
                }
            })
            .collect()
    });
    harness.gate.acquired();
    let ids: [SourceId; 2] = ids.try_into().unwrap();
    let mut store = harness.channel();
    let mut rotation = store.rotation().unwrap();
    for source in &ids {
        rotation.links.insert(
            source_key(source),
            SourceLink {
                source: source.clone(),
                seq: 1,
                parent: None,
                committed_at: Utc::now(),
                boundary: Boundary::Pending {
                    candidates: vec![0],
                },
                hot_candidate: None,
            },
        );
    }
    store.write_rotation(&rotation).unwrap();
    store.set_binding_checkpoint(1).unwrap();
    let event = BindingEvent {
        seq: 1,
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        tmux_session: "boundary-health".into(),
        execution_nonce: "boundary-health".into(),
        record: BindingRecord::Bound {
            old: None,
            new: BindingTarget::Source(ids[0].clone()),
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: "session_start".into(),
                received_at: Utc::now(),
                reclaims: false,
            },
        },
        committed_at: Utc::now(),
    };
    let bindings = Arc::new(Bindings {
        event,
        failed: AtomicBool::new(false),
        notice: tokio::sync::watch::channel(1).0,
    });
    (harness, ids, bindings)
}

fn writer(harness: &Harness, router: &Arc<AlarmRouter>) -> HealthWriter {
    ChannelWriter::new(
        harness.channel(),
        Arc::clone(&harness.gate),
        Arc::clone(&harness.port),
        Arc::clone(&harness.lease),
        Arc::clone(router),
    )
}

fn resume(
    writer: &mut HealthWriter,
    bindings: &Arc<Bindings>,
    suspension: Suspension,
) -> Sources<Bindings> {
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, Arc::clone(bindings))
        .with_suspension(suspension);
    sources
        .resume(
            writer,
            &mut UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
            &mut VecDeque::new(),
        )
        .unwrap();
    sources
}

fn active(health: &AlarmHealth, kind: &str, channel: u64) -> bool {
    health
        .current_at(std::time::Instant::now())
        .contains(&format!("tui_o:{kind}:{channel}"))
}

fn resolve(harness: &Harness, source: &SourceId) {
    harness
        .store
        .seed_boundary_resolved(CHANNEL, source, 0)
        .unwrap();
}

#[test]
fn c07_capture_excludes_suspended_pending_but_counts_retired_pending_across_resume() {
    let (harness, ids, bindings) = fixture();
    harness.channel().set_retired(&ids[1], true).unwrap();
    let health = Arc::new(AlarmHealth::default());
    let router = Arc::new(AlarmRouter::new(None, None, Arc::clone(&health)));
    let suspension = Suspension::default();
    suspension.extend("boundary-health".into(), [ids[0].clone()]);
    let mut current = writer(&harness, &router);
    let mut sources = resume(&mut current, &bindings, suspension.clone());
    assert!(current.store().cursor(&ids[1]).unwrap().retired);
    assert!(active(&health, "boundary_pending", CHANNEL));

    suspension.extend("boundary-health".into(), [ids[1].clone()]);
    sources
        .capture(
            &mut current,
            &mut UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
            &mut VecDeque::new(),
        )
        .unwrap();
    assert!(!active(&health, "boundary_pending", CHANNEL));
    drop((sources, current));

    router.raise(
        CHANNEL,
        WriterAlarm::BoundaryPending {
            source: ids[0].clone(),
        },
    );
    let mut current = writer(&harness, &router);
    resume(&mut current, &bindings, suspension);
    assert!(!active(&health, "boundary_pending", CHANNEL));
    assert!(
        current
            .store()
            .rotation()
            .unwrap()
            .links
            .values()
            .all(|link| matches!(link.boundary, Boundary::Pending { .. }))
    );
}

#[test]
fn resume_only_raises_a_pending_boundary_for_the_current_source() {
    let (harness, [current, old], bindings) = fixture();
    for retired in [false, true] {
        harness.channel().set_retired(&old, retired).unwrap();
        Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone())
            .resume(
                &mut harness.writer(),
                &mut UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
                &mut VecDeque::new(),
            )
            .unwrap();
        assert_eq!(
            harness.alarms.taken(),
            [WriterAlarm::BoundaryPending {
                source: current.clone(),
            }]
        );
    }
}

#[tokio::test]
async fn ended_pending_thread_restarts_three_times_and_retires_after_one_notice() {
    use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
    use crate::services::tui_o::alarm::tests::{router, sent};
    use crate::services::tui_o::cutover;
    use crate::services::tui_o::store::thread_children::ChildStore;
    use crate::services::tui_o::writer::{actor, host};
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use tokio::sync::watch;

    let (parent, channel) = (92_431, 924_310_000_001);
    let h = Harness::before_adoption(channel)
        .initialize_for_parent(Some((parent, CodexTui)), |_| vec![]);
    let _root = crate::config::set_agentdesk_root_for_test(h._runtime.path());
    let _channels = cutover::test_override::force_channels(&[(parent, CodexTui)]);
    cutover::boot_snapshot()
        .unwrap()
        .record_child_fixture(h.channel().init());
    h.gate.acquired();
    let provider = ShadowProvider::Codex;
    let at = Utc::now() - chrono::TimeDelta::hours(5);
    let line = serde_json::json!({"type":"response_item","timestamp":at,"payload":{
        "type":"message","role":"assistant","id":"old","content":[{"type":"output_text","text":"old answer"}]}});
    let (_, source) = transition::transcript(
        &h._runtime.path().join("init"),
        "turn.jsonl",
        "s",
        format!("{line}\n").as_bytes(),
    );
    let bindings = Arc::new(FakeBindings::new());
    let mut event = bound(
        1,
        None,
        BindingTarget::Source(source.clone()),
        BindingCause::Unknown,
        None,
    );
    (event.channel_id, event.provider, event.committed_at) = (channel, provider, at);
    bindings.commit(event);
    let mut sources = Sources::new(channel, provider, bindings.clone());
    let mut initial = h.writer();
    let mut deriver = UnitDeriver::new(channel, provider);
    let mut owed = VecDeque::new();
    sources
        .resume(&mut initial, &mut deriver, &mut owed)
        .unwrap();
    sources.follow(&mut initial).unwrap();
    sources
        .capture(&mut initial, &mut deriver, &mut owed)
        .unwrap();
    assert!(owed.is_empty());
    drop((initial, sources));

    let mut notices = Vec::new();
    for _ in 0..3 {
        let (alarms, recorder, _) = router(None);
        let writer = ChannelWriter::new(
            h.channel(),
            h.gate.clone(),
            h.port.clone(),
            h.lease.clone(),
            alarms,
        );
        let (stop, stopped) = watch::channel(false);
        let (resume, mut ready) = watch::channel(false);
        let task = actor::spawn_projecting(
            &WriterConfig {
                enabled: true,
                producer_absent: true,
            },
            None,
            writer,
            provider,
            bindings.clone(),
            (
                stopped,
                resume,
                watch::channel(None).0,
                actor::Owing::default(),
            ),
        )
        .unwrap();
        await_within(ready.wait_for(|ready| *ready), WAIT_CAP)
            .await
            .unwrap();
        await_within(halt(stop, task), WAIT_CAP).await;
        notices.extend(sent(&recorder));
    }
    let ready = host::process_readiness();
    let io = host::test_io::TestHost::new([(channel, source)]);
    let child = cutover::boot_ownership()
        .into_iter()
        .filter(|c| c.0 == channel)
        .collect();
    let handles = host::start_managed(provider, true, child, || host::HostParts {
        io: io.clone(),
        runtime_root: Some(h._runtime.path().into()),
        gate: h.gate.clone(),
        readiness: ready.clone(),
    });
    assert_eq!(handles.len(), 1);
    assert!(host::keep_stoppable(handles).is_empty());
    poll_within(
        async || {
            ready
                .accepts(channel)
                .then_some(())
                .ok_or_else(|| "child writer".to_owned())
        },
        WAIT_CAP,
        "child writer",
    )
    .await
    .unwrap();
    let ticket = host::ChildStores.pin(channel).unwrap();
    let retired = await_within(
        host::ChildStores.retire(ticket, Box::pin(async { Ok(false) })),
        WAIT_CAP,
    )
    .await;
    assert!(retired.is_ok(), "{retired:?}, {notices:?}");
    assert!(cutover::child_dormant(channel));
    assert!(h.port.posts().is_empty() && io.posts.to(channel).is_empty());
    let when = at
        .with_timezone(&chrono_tz::Asia::Seoul)
        .format("%H:%M")
        .to_string();
    assert!(
        matches!(&notices[..], [(to, text)] if *to == channel && text.contains(&when) && !text.contains("old answer")),
        "{notices:?}"
    );
}
