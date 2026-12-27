use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use super::super::effort_restart_baseline_tests::{Fixture, LABEL, append, prompt};
use super::super::*;
use super::*;
use crate::services::tui_o::writer::input_facts::{Ordered, TurnState};

fn fold(fixture: &Fixture) -> InputFacts {
    let mut facts = prepare(
        InputFacts::open(fixture.binding.clone()),
        &fixture.live(),
        &fixture.key,
    )
    .unwrap();
    facts.poll(u64::MAX).unwrap();
    facts
}

fn open_id(facts: &mut InputFacts) -> Option<String> {
    match facts.poll(u64::MAX).unwrap().state {
        TurnState::Open { native_turn_id } => native_turn_id,
        state => panic!("expected open, got {state:?}"),
    }
}

#[test]
fn old_end_cannot_close_new_open() {
    for (channel, id) in [(8_109_220_010, "new"), (8_109_220_011, "old")] {
        let fixture = Fixture::new(channel, &[prompt("old")]);
        let cutoff = std::fs::metadata(&fixture.binding.source.path)
            .unwrap()
            .len();
        fixture.store_end(&fixture.end("old", cutoff, cutoff));
        append(&fixture.binding.source.path, &[prompt(id)]);
        let mut facts = fold(&fixture);
        assert_eq!(
            facts
                .events()
                .iter()
                .filter(|event| matches!(event, Ordered::Opened { .. }))
                .count(),
            2
        );
        assert!(
            !facts
                .events()
                .iter()
                .any(|event| matches!(event, Ordered::Closed { .. }))
        );
        assert_eq!(open_id(&mut facts).as_deref(), Some(id));
        assert!(!facts.restart_ended());
        let watch = fixture.boot();
        lock(&watch).grew_at = Instant::now();
        assert_eq!(fixture.ask(&watch).0, observed(Activity::Busy, "open"));
    }

    let fixture = Fixture::new(8_109_220_012, &[prompt("old")]);
    let cutoff = std::fs::metadata(&fixture.binding.source.path)
        .unwrap()
        .len();
    let end = fixture.end("old", cutoff, cutoff);
    fixture.store_end(&end);
    let scripted = Scripted::new(&fixture, vec![end]);
    let ports: Arc<dyn Ports> = scripted.clone();
    let watch = Arc::new(Mutex::new(Watch::default()));
    let ask = || {
        judge(
            &watch,
            &ports,
            fixture.key.provider,
            fixture.key.channel,
            Target::Bound(LABEL.into()),
        )
    };
    assert_eq!(ask().0, observed(Activity::Unknown, "catching_up"));
    scripted.run();
    assert_eq!(ask().0, observed(Activity::Idle, "effort_restart_ended"));
    append(&fixture.binding.source.path, &[prompt("old")]);
    assert_eq!(ask().0, observed(Activity::Busy, "open"));
    assert!(lock(&scripted.jobs).is_empty());
}

#[test]
fn physical_end_after_manual_compact_matches_the_open_turn() {
    let fixture = Fixture::new(
        8_109_220_150,
        &[
            json!({"type":"user","uuid":"compact-command","message":{"content":"<command-name>/compact</command-name>"}}),
            json!({"type":"user","uuid":"compact-out","message":{"content":"<local-command-stdout>Compacted (fixture)</local-command-stdout>"}}),
            prompt("next-real"),
        ],
    );
    let watch = fixture.boot();
    lock(&watch).grew_at = Instant::now();
    assert_eq!(fixture.ask(&watch).0, observed(Activity::Busy, "open"));
    let history = fixture
        .live()
        .binding_events(fixture.key.channel, fixture.key.provider)
        .unwrap();
    let mut facts = InputFacts::open(fixture.binding.clone()).unwrap();
    assert_eq!(open_id(&mut facts).as_deref(), Some("compact-command"));
    assert!(
        facts
            .record_physical_end(
                fixture.root.path(),
                "effort-compact-end".into(),
                history.last().unwrap()
            )
            .unwrap()
    );
    assert_eq!(
        fixture.ask(&fixture.boot()).0,
        observed(Activity::Idle, "effort_restart_ended")
    );
}

struct Scripted {
    history: Vec<BindingEvent>,
    ends: Vec<RestartEnd>,
    reads: AtomicUsize,
    jobs: Mutex<Vec<Job>>,
}

impl Ports for Scripted {
    fn binding_seq(&self, _: u64) -> Result<u64, String> {
        Ok(1)
    }
    fn binding_events(&self, _: u64, _: ShadowProvider) -> Result<Vec<BindingEvent>, String> {
        Ok(self.history.clone())
    }
    fn session_present(&self, _: &str) -> bool {
        true
    }
    fn final_ready(&self, _: &str) -> bool {
        false
    }
    fn claude_busy(&self, _: &str) -> claude_activity::Busy {
        false.into()
    }
    fn liveness(&self, _: ShadowProvider, _: u64, _: &str) -> SessionLiveness {
        SessionLiveness::Alive
    }
    fn spawn(&self, job: Job) -> bool {
        lock(&self.jobs).push(job);
        true
    }
    fn restart_ends(&self, _: u64) -> Result<Vec<RestartEnd>, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.ends.clone())
    }
}

impl Scripted {
    fn new(fixture: &Fixture, ends: Vec<RestartEnd>) -> Arc<Self> {
        Arc::new(Self {
            history: fixture
                .live()
                .binding_events(fixture.key.channel, fixture.key.provider)
                .unwrap(),
            ends,
            reads: AtomicUsize::new(0),
            jobs: Mutex::new(Vec::new()),
        })
    }

    fn run(&self) {
        let jobs = std::mem::take(&mut *lock(&self.jobs));
        assert_eq!(jobs.len(), 1);
        jobs.into_iter().for_each(|job| job());
    }
}

#[test]
fn durable_end_survives_a_volume_dev_renumber() {
    let fixture = Fixture::new(8_109_220_080, &[prompt("old")]);
    let cutoff = std::fs::metadata(&fixture.binding.source.path)
        .unwrap()
        .len();
    let end = fixture.end("old", cutoff, cutoff);
    fixture.store_end(&end);
    let history = fixture
        .live()
        .binding_events(fixture.key.channel, fixture.key.provider)
        .unwrap();
    let shift = 1 << 40;
    let _reboot = crate::services::tui_o::shadow::capture::renumber::shift(
        &fixture.binding.source.path,
        shift,
    );
    for refreshed in [false, true] {
        let mut binding = fixture.binding.clone();
        if refreshed {
            binding.source.dev ^= shift;
        }
        let checked = crate::services::tui_o::writer::restart_end::validated(
            vec![end.clone()],
            &history,
            &binding,
        )
        .unwrap();
        assert_eq!(checked.len(), 1);
        assert_eq!(checked[0].source, binding.source);
        let mut facts = InputFacts::open(binding).unwrap();
        facts.set_restart_ends(checked);
        assert_eq!(facts.poll(u64::MAX).unwrap().state, TurnState::Idle);
        assert!(facts.restart_ended());
        assert_eq!(facts.last_close_aborted(), None);
    }
    assert_eq!(
        fixture.ask(&fixture.boot()).0,
        observed(Activity::Idle, "effort_restart_ended")
    );
}

#[test]
fn stale_stop_failure_is_quiet_until_original_source_resumes() {
    use crate::services::tui_o::shadow::binding_reader::source_id_for;
    use crate::services::tui_o::store::restart_end::TurnFailure;
    use crate::services::tui_o::writer::restart_end::validated_durable;

    let mut fixture = Fixture::new(8_109_228_651, &[]);
    let path = &fixture.binding.source.path;
    let cutoff = append(path, &[prompt("old")]);
    let mut end = fixture.end("old", cutoff, cutoff);
    end.failure = Some(TurnFailure { error: None });
    fixture.store_end(&end);
    append(
        path,
        &[
            json!({"type":"assistant","isApiErrorMessage":true,"error":"rate_limit",
        "uuid":"error","message":{"id":"error","content":[{"type":"text","text":"API Error"}]}}),
        ],
    );
    let next = fixture.root.path().join("next.jsonl");
    std::fs::copy(path, &next).unwrap();
    let original = std::mem::replace(
        &mut fixture.binding.source,
        source_id_for("next", &next).unwrap(),
    );

    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(log.reopen().unwrap())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let count = |level: &str| {
        std::fs::read_to_string(log.path())
            .unwrap()
            .lines()
            .filter(|line| line.contains(level) && line.contains("restart end not applied"))
            .count()
    };
    for _ in 0..2 {
        assert_eq!(open_id(&mut fold(&fixture)).as_deref(), Some("old"));
    }
    assert_eq!(count("WARN"), 0);
    assert_eq!(count("DEBUG"), 2);

    fixture.binding.source = original;
    assert_eq!(
        fold(&fixture).poll(u64::MAX).unwrap().state,
        TurnState::Idle
    );
    assert_eq!(count("WARN"), 0);
    assert!(
        validated_durable(vec![end], &[], &fixture.binding)
            .unwrap()
            .is_empty()
    );
    assert_eq!(count("WARN"), 1);
}
