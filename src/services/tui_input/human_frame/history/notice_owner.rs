//! Notice attribution is historical and source-bound; it grants no input or stop authority.
use super::*;
use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use std::collections::{HashMap, HashSet};

mod absorption;
use absorption::AbsorptionLookup;
#[cfg(unix)]
pub(crate) use absorption::{AbsorptionProofs, ConsumedAbsorptions};
mod census;
mod context_observation;
#[cfg(any(test, feature = "test-support"))]
pub use context_observation::tests as context_observation_tests;
pub(crate) mod generation;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use census::tests::{Stage as CensusStage, fail_once as fail_census_once};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Owned,
    Unowned,
    Pending(&'static str),
}

type Stamp = Fingerprint;
struct ContextObservation {
    stamp: Option<Stamp>,
    unavailable: bool,
    changed: bool,
    frames: HashSet<String>,
}

#[derive(Clone, Copy)]
enum Relevance {
    Related,
    Unrelated,
    Uncertain,
}
type Contexts = HashMap<PathBuf, ContextObservation>;
type Answers = HashMap<String, (u64, Vec<String>, Decision)>;

struct Scope {
    origin: NoticeOrigin,
    executions: Contexts,
    history_stamp: Option<Stamp>,
    history_rows: Option<blake3::Hash>,
    binding_stamp: Option<Fingerprint>,
    observed_native: Option<Fingerprint>,
    prefix: String,
    owners: HashMap<String, String>,
    retry_at: Option<tokio::time::Instant>,
    retry_rearmed: bool,
    /// Retries already spent on these same inputs; each doubles the next wait up to a minute.
    repeats: u32,
    through: u64,
    native_stamp: Option<Fingerprint>,
    exact: Answers,
    census: Answers,
    absorbed: absorption::Proven,
}

impl Scope {
    fn covers(&self, origin: &NoticeOrigin) -> bool {
        origin.record.end <= self.through
            && self.native_stamp.as_ref().is_some_and(|held| {
                census::fingerprint(&origin.record.source).as_ref() == Some(held)
            })
    }

    fn retry_due(&self) -> bool {
        self.retry_at
            .is_some_and(|at| tokio::time::Instant::now() >= at)
    }

    fn reuse_for_history_change(&mut self, history: &Option<Stamp>) -> bool {
        if self.retry_due() {
            if self.retry_rearmed {
                return false;
            }
            self.retry_at =
                Some(tokio::time::Instant::now() + generation::retry_delay(self.repeats));
            self.retry_rearmed = true;
        }
        self.history_stamp.clone_from(history);
        true
    }

    fn same_inputs(
        &self,
        store: &ChannelStore,
        (observations, shared): (&mut context_observation::Observations, &mut Shared),
    ) -> bool {
        let cursor = store.cursor(&self.origin.record.source);
        self.binding_stamp == shared.binding(store)
            && self.observed_native == shared.native(&self.origin.record.source.path)
            && self.through == cursor.map_or(0, |c| c.captured_through)
            && self.prefix == cursor.map_or("", |c| c.prefix_hash.as_str())
            && self
                .executions
                .iter()
                .all(|(p, observed)| !observed.changed && observations.stamp(p) == observed.stamp)
    }
}

fn binding_stamp(store: &ChannelStore) -> Option<Fingerprint> {
    crate::services::tui_prompt_dedupe::binding_events::log_path(store.init().channel)
        .ok()
        .flatten()
        .as_deref()
        .and_then(generation::fingerprint)
}

/// Binding log and native source stamps, taken once per refresh rather than once per kept scope.
/// As with context stamps, a zero inode cannot detect replacement and is taken again.
#[derive(Default)]
struct Shared {
    binding: Option<Option<Fingerprint>>,
    native: HashMap<PathBuf, Option<Fingerprint>>,
}

impl Shared {
    fn binding(&mut self, store: &ChannelStore) -> Option<Fingerprint> {
        self.binding
            .get_or_insert_with(|| binding_stamp(store))
            .clone()
    }

    fn native(&mut self, path: &Path) -> Option<Fingerprint> {
        if let Some(kept) = self.native.get(path) {
            return kept.clone();
        }
        let stamp = generation::fingerprint(path);
        if stamp.as_ref().is_none_or(|stamp| stamp.ino != 0) {
            self.native.insert(path.to_path_buf(), stamp.clone());
        }
        stamp
    }
}

#[derive(Default)]
pub struct Batch {
    stamp: Option<Stamp>,
    scopes: Vec<Scope>,
    native: census::Cache,
    gauge: crate::services::process_boot::Gauge<
        { crate::services::process_boot::cache::NOTICE_BATCH },
    >,
}

fn file_stamp(path: &Path) -> Option<Stamp> {
    generation::fingerprint(path)
}

fn stamp() -> Option<Stamp> {
    file_stamp(&path().ok()?)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static CENSUS_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn same_scope(a: &NoticeOrigin, b: &NoticeOrigin) -> bool {
    a.record.source == b.record.source
        && a.logical_session == b.logical_session
        && a.execution_nonce == b.execution_nonce
        && a.binding_seq == b.binding_seq
}

impl Batch {
    #[cfg(any(test, feature = "test-support"))]
    pub fn prepare(store: &ChannelStore) -> Self {
        let mut batch = Self::default();
        batch.refresh(store, None);
        batch
    }

    pub(crate) fn refresh(&mut self, store: &ChannelStore, lookup: Option<&AbsorptionLookup<'_>>) {
        let history = path();
        let before = history.as_ref().ok().and_then(|path| file_stamp(path));
        self.stamp = before.clone();
        let mut previous = std::mem::take(&mut self.scopes);
        let mut sessions = HashMap::new();
        let mut native = HashMap::new();
        let mut observations = context_observation::Observations::default();
        let mut shared = Shared::default();
        let notices = store.ledger().input_notices();
        for (id, evidence) in &notices.evidence {
            if evidence.raw_record().is_none()
                || notices.terminal(store.ledger(), id, evidence)
                || notices.unresolved.contains_key(id)
            {
                continue;
            }
            let Some(origin) = evidence.origin.as_deref() else {
                continue;
            };
            if self.scopes.iter().any(|s| same_scope(&s.origin, origin)) {
                continue;
            }
            let prior = previous.iter().position(|s| {
                same_scope(&s.origin, origin)
                    && s.same_inputs(store, (&mut observations, &mut shared))
            });
            if let Some(at) = prior
                && previous[at].history_stamp == before
                && !previous[at].retry_due()
            {
                self.scopes.push(previous.swap_remove(at));
                continue;
            }
            let session = origin.logical_session.as_str();
            let (session_rows, rows_digest) = sessions.entry(session).or_insert_with(|| {
                let rows = history
                    .as_ref()
                    .ok()
                    .and_then(|path| HistoryRows::read(path, session).ok());
                let digest = rows.as_ref().and_then(HistoryRows::fingerprint);
                (rows, digest)
            });
            let mut repeats = 0;
            if let Some(at) = prior {
                let kept = &mut previous[at];
                let same_history = kept.history_stamp == before;
                let same_rows = rows_digest.is_some() && kept.history_rows == *rows_digest;
                if !same_history && same_rows && kept.reuse_for_history_change(&before) {
                    self.scopes.push(previous.swap_remove(at));
                    continue;
                }
                if (same_history || same_rows) && kept.retry_due() {
                    repeats = kept.repeats.saturating_add(1);
                }
            }
            let (through, native_stamp, rows) = native
                .entry(origin.record.source.clone())
                .or_insert_with(|| {
                    let cursor = store.cursor(&origin.record.source);
                    let through = cursor.map_or(0, |c| c.captured_through);
                    let prefix = cursor.map_or("", |c| c.prefix_hash.as_str());
                    let (stamp, rows) = self.native.read(&origin.record.source, through, prefix);
                    (through, stamp, rows)
                });
            let mut executions = HashMap::new();
            let attributed = session_rows
                .as_ref()
                .and_then(|rows| {
                    candidates(
                        rows,
                        origin,
                        store.init().channel,
                        &mut executions,
                        &mut observations,
                        Original::materialize,
                    )
                    .ok()
                })
                .map(|(entries, blocked)| {
                    let (absorbed, reserved) = absorption::collect(
                        store,
                        origin,
                        &entries,
                        &blocked,
                        native_stamp.as_ref(),
                        lookup,
                    );
                    let (exact, census, owners) = attribute(
                        &entries,
                        &blocked,
                        rows.as_deref().map(Vec::as_slice),
                        &reserved,
                    );
                    (exact, census, owners, absorbed)
                });
            let observed_native = generation::fingerprint(&origin.record.source.path);
            let stable_stamp = native_stamp
                .clone()
                .filter(|fp| Some(fp) == observed_native.as_ref());
            let transient = stable_stamp.is_none()
                && observed_native.as_ref().is_some_and(|fp| {
                    fp.dev == origin.record.source.dev && fp.ino == origin.record.source.ino
                });
            let unstable = attributed.is_none()
                || rows.is_none()
                || transient
                || executions.values().any(|e| e.unavailable);
            let (exact, census, owners, absorbed) = attributed.unwrap_or_default();
            self.scopes.push(Scope {
                origin: origin.clone(),
                executions,
                history_stamp: before.clone(),
                history_rows: *rows_digest,
                binding_stamp: binding_stamp(store),
                observed_native,
                prefix: store
                    .cursor(&origin.record.source)
                    .map_or(String::new(), |c| c.prefix_hash.clone()),
                owners,
                retry_at: unstable.then(|| {
                    tokio::time::Instant::now()
                        + if transient {
                            tokio::time::Duration::ZERO
                        } else {
                            generation::retry_delay(repeats)
                        }
                }),
                retry_rearmed: transient,
                repeats: if unstable && !transient { repeats } else { 0 },
                through: *through,
                native_stamp: stable_stamp,
                exact,
                census,
                absorbed,
            });
        }
        let changed = observations.changed();
        for scope in &mut self.scopes {
            for (path, observed) in &mut scope.executions {
                observed.changed = changed.contains(path);
            }
        }
        if before != stamp() {
            self.scopes.clear();
        }
        self.measure();
    }

    /// Reports kept scopes and census sources to the process memory samples.
    fn measure(&self) {
        let (sources, census_bytes) = self.native.size();
        let answer = size_of::<(String, (u64, Vec<String>, Decision))>();
        let scope_bytes = self.scopes.iter().map(|scope| {
            let owners: usize = scope
                .owners
                .iter()
                .map(|(row, owner)| row.len() + owner.len())
                .sum();
            let answers = scope.exact.len() + scope.census.len();
            size_of::<Scope>()
                + scope.prefix.len()
                + owners
                + answers * answer
                + scope.executions.len() * size_of::<(PathBuf, ContextObservation)>()
        });
        self.gauge.set(
            self.scopes.len() + sources,
            scope_bytes.sum::<usize>() + census_bytes,
        );
    }

    pub(crate) fn transient(&self, source: &crate::services::tui_o::shadow::SourceId) -> bool {
        self.scopes.iter().any(|s| {
            s.origin.record.source == *source
                && s.native_stamp.is_none()
                && s.observed_native
                    .as_ref()
                    .is_some_and(|fp| fp.dev == source.dev && fp.ino == source.ino)
        })
    }

    pub(crate) fn owned_proof(
        &self,
        origin: &NoticeOrigin,
        row: &str,
        prompt: &str,
    ) -> Option<String> {
        (self.decision(origin, row, prompt) == Decision::Owned)
            .then(|| {
                self.scopes
                    .iter()
                    .find(|s| same_scope(&s.origin, origin))?
                    .owners
                    .get(row)
                    .cloned()
            })
            .flatten()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn decision_for_test(&self, origin: &NoticeOrigin, row: &str, prompt: &str) -> Decision {
        self.decision(origin, row, prompt)
    }

    pub(crate) fn reevaluate_source(&mut self, source: &crate::services::tui_o::shadow::SourceId) {
        for scope in self
            .scopes
            .iter_mut()
            .filter(|s| &s.origin.record.source == source)
        {
            scope.retry_at = Some(tokio::time::Instant::now());
            scope.retry_rearmed = true;
        }
    }

    pub(crate) fn absorbed_owner(&self, origin: &NoticeOrigin, prompt: &str) -> Option<String> {
        self.absorbed_answer(origin, prompt)?.clone()
    }

    pub(crate) fn absorbed_unowned(&self, origin: &NoticeOrigin, prompt: &str) -> bool {
        self.absorbed_answer(origin, prompt)
            .is_some_and(Option::is_none)
    }

    fn absorbed_answer(&self, origin: &NoticeOrigin, prompt: &str) -> Option<&Option<String>> {
        let scope = self.valid_scope(origin, &class_hashes(prompt)).ok()?;
        if !scope.covers(origin) {
            return None;
        }
        scope
            .absorbed
            .get(&(origin.record.start, origin.record.end))
    }

    fn valid_scope(&self, origin: &NoticeOrigin, hashes: &[String]) -> Result<&Scope, Decision> {
        if self.stamp != stamp() {
            return Err(Decision::Pending("history_snapshot_changed"));
        }
        let Some(scope) = self.scopes.iter().find(|s| same_scope(&s.origin, origin)) else {
            return Err(Decision::Pending("original_binding_missing"));
        };
        if scope.executions.iter().any(|(path, observed)| {
            observed.frames.iter().any(|h| hashes.contains(h))
                && (observed.changed || file_stamp(path).as_ref() != observed.stamp.as_ref())
        }) {
            return Err(Decision::Pending("execution_context_changed"));
        }
        Ok(scope)
    }

    pub(crate) fn decision(&self, origin: &NoticeOrigin, row: &str, prompt: &str) -> Decision {
        let hashes = class_hashes(prompt);
        let scope = match self.valid_scope(origin, &hashes) {
            Ok(scope) => scope,
            Err(answer) => return answer,
        };
        if let Some((offset, frames, answer)) = scope.exact.get(row)
            && *offset <= origin.record.start
            && frames.iter().any(|h| hashes.contains(h))
        {
            return *answer;
        }
        if !scope.covers(origin) {
            return Decision::Pending("native_census_unavailable");
        }
        scope
            .census
            .get(row)
            .filter(|(offset, frames, _)| {
                *offset == origin.record.start && frames.iter().any(|h| hashes.contains(h))
            })
            .map_or(
                Decision::Pending("native_census_unavailable"),
                |(_, _, answer)| *answer,
            )
    }
}

type Blocked = Vec<(String, &'static str)>;
#[derive(Serialize)]
struct Registration {
    namespace: String,
    key: serde_json::Value,
    frame_hash: String,
    class_hash: String,
    source: Option<v2::Source>,
}

#[derive(Serialize)]
enum HistoryRows {
    Legacy(Vec<Entry>),
    Scoped(Vec<(Option<Entry>, Option<Registration>)>),
}

impl HistoryRows {
    fn read(path: &Path, session: &str) -> Result<Self, String> {
        let rows = v2::reader::select_notice_rows(path, session, |entry, registration| {
            (
                entry.cloned(),
                registration.map(|r| Registration {
                    namespace: r.namespace.into(),
                    key: r.key.clone(),
                    frame_hash: r.frame_hash.into(),
                    class_hash: r.class_hash.into(),
                    source: r.source.cloned(),
                }),
            )
        })?;
        match rows {
            Some(rows) => Ok(Self::Scoped(rows)),
            None => Ok(Self::Legacy(
                read(path)?
                    .entries
                    .into_iter()
                    .filter(|entry| entry.provider == "claude" && entry.session == session)
                    .collect(),
            )),
        }
    }

    fn fingerprint(&self) -> Option<blake3::Hash> {
        let mut hash = blake3::Hasher::new();
        serde_json::to_writer(&mut hash, self).ok()?;
        Some(hash.finalize())
    }
}

struct Execution {
    nonce: Option<String>,
    root: Option<String>,
    tmux: bool,
    frame: String,
}

struct Original {
    entry: Entry,
    namespace: String,
    key: serde_json::Value,
}

impl Original {
    fn materialize(mut self) -> Result<Entry, String> {
        self.entry.id = serde_json::to_string(&(self.namespace, self.key))
            .map_err(|error| error.to_string())?;
        Ok(self.entry)
    }
}

struct Bound {
    class_hash: String,
    original: Result<Option<Original>, &'static str>,
}

enum Candidate {
    Keyless(Entry),
    Mismatch(String),
    Scoped(Execution, Option<Bound>),
}

fn candidates(
    history: &HistoryRows,
    origin: &NoticeOrigin,
    channel: u64,
    executions: &mut Contexts,
    observations: &mut context_observation::Observations,
    mut materialize: impl FnMut(Original) -> Result<Entry, String>,
) -> Result<(Vec<Entry>, Blocked), String> {
    let source = &origin.record.source;
    let same = |e: &Entry| e.path == source.path && e.file == [source.dev, source.ino];
    let rows = match history {
        HistoryRows::Scoped(rows) => rows,
        HistoryRows::Legacy(rows) => {
            let mut entries = Vec::new();
            let mut blocked = Vec::new();
            for entry in rows {
                if same(entry) {
                    entries.push(entry.clone());
                } else {
                    blocked.push((entry.class_hash.clone(), "registration_source_mismatch"));
                }
            }
            return Ok((entries, blocked));
        }
    };
    let rows = rows.iter().filter_map(|(entry, r)| {
        if let Some(entry) = entry.as_ref().filter(|entry| !same(entry)) {
            return Some(Candidate::Mismatch(entry.class_hash.clone()));
        }
        let Some(r) = r.as_ref() else {
            return entry.as_ref().map(|entry| {
                let mut entry = entry.clone();
                entry.id = format!("legacy:{}", entry.id);
                Candidate::Keyless(entry)
            });
        };
        let attempt = &r.key["attempt"];
        if attempt["provider"] != "claude" || attempt["target"]["owner"] != origin.logical_session {
            return entry
                .as_ref()
                .map(|e| Candidate::Mismatch(e.class_hash.clone()));
        }
        let target = &attempt["target"];
        let execution = Execution {
            nonce: target["execution_nonce"].as_str().map(str::to_owned),
            root: target["root"].as_str().map(str::to_owned),
            tmux: target["host"] == "tmux",
            frame: r.class_hash.to_owned(),
        };
        let bound = entry.as_ref().map(|entry| Bound {
            class_hash: entry.class_hash.clone(),
            original: historical_match(r, entry, origin).map(|matches| {
                matches.then(|| Original {
                    entry: entry.clone(),
                    namespace: r.namespace.to_owned(),
                    key: r.key.clone(),
                })
            }),
        });
        Some(Candidate::Scoped(execution, bound))
    });

    let mut entries = Vec::new();
    let mut blocked = Vec::new();
    for candidate in rows {
        let (execution, bound) = match candidate {
            Candidate::Keyless(entry) => {
                entries.push(entry);
                continue;
            }
            Candidate::Mismatch(frame) => {
                blocked.push((frame, "registration_source_mismatch"));
                continue;
            }
            Candidate::Scoped(execution, bound) => (execution, bound),
        };
        let relation = if execution.nonce.as_deref() == Some(origin.execution_nonce.as_str()) {
            Relevance::Related
        } else {
            resumed_execution(&execution, origin, channel, executions, observations)
        };
        match (relation, bound) {
            (Relevance::Related, Some(bound)) => {
                if let Some(original) = bound.original? {
                    entries.push(materialize(original)?);
                } else {
                    blocked.push((bound.class_hash, "registration_source_mismatch"));
                }
            }
            (Relevance::Related, None) => blocked.push((execution.frame, "unbound_pre_source")),
            (Relevance::Uncertain, bound) => blocked.push((
                bound.map_or(execution.frame, |bound| bound.class_hash),
                "execution_context_unavailable",
            )),
            (Relevance::Unrelated, Some(bound)) => {
                blocked.push((bound.class_hash, "registration_source_mismatch"))
            }
            (Relevance::Unrelated, None) => {}
        }
    }
    Ok((entries, blocked))
}

fn resumed_execution(
    attempt: &Execution,
    origin: &NoticeOrigin,
    channel: u64,
    executions: &mut Contexts,
    observations: &mut context_observation::Observations,
) -> Relevance {
    use crate::services::tui_prompt_dedupe::binding_context;
    let Some(nonce) = attempt.nonce.as_deref() else {
        return Relevance::Uncertain;
    };
    let Ok(path) = binding_context::context_path("claude", nonce) else {
        return Relevance::Uncertain;
    };
    let read = observations.observe(&path, nonce);
    let observed = executions
        .entry(path)
        .or_insert_with(|| ContextObservation {
            stamp: read.stamp.clone(),
            unavailable: read.unavailable,
            changed: false,
            frames: HashSet::new(),
        });
    observed.unavailable |= read.unavailable;
    observed.frames.insert(attempt.frame.clone());
    if read.unavailable {
        return Relevance::Uncertain;
    }
    let Some(context) = &read.context else {
        return Relevance::Uncertain;
    };
    if attempt.tmux
        && context.tmux_session == origin.logical_session
        && context.channel_id == Some(channel)
        && attempt.root.as_deref() == Some(context.owner_runtime_root.as_str())
        && matches!(context.launch_mode.as_str(), "resume" | "fresh")
        && context.expected_native_session_id.as_deref()
            == Some(origin.record.source.session_id.as_str())
    {
        Relevance::Related
    } else {
        Relevance::Unrelated
    }
}

fn historical_match(
    registration: &Registration,
    entry: &Entry,
    origin: &NoticeOrigin,
) -> Result<bool, &'static str> {
    let source = &origin.record.source;
    let bound = registration
        .source
        .as_ref()
        .ok_or("registration source missing")?;
    let key = &registration.key;
    let expected = &key["attempt"]["source"];
    let path_matches = |path: &serde_json::Value| {
        bound
            .transcript
            .to_str()
            .is_some_and(|bound| path.as_str() == Some(bound))
    };
    let expectation = match expected["kind"].as_str() {
        Some("existing") => {
            expected["session_id"] == bound.session_id
                && path_matches(&expected["transcript"])
                && expected["file"].as_array().is_some_and(|file| {
                    file.len() == 2
                        && file
                            .iter()
                            .zip(bound.file)
                            .all(|(a, b)| a.as_u64() == Some(b))
                })
                && expected["offset"].as_u64() == Some(bound.offset)
        }
        Some("pre_source") => {
            (expected["expected_session_id"].is_null()
                || expected["expected_session_id"] == bound.session_id)
                && (expected["expected_transcript"].is_null()
                    || path_matches(&expected["expected_transcript"]))
                && (expected["binding_watermark"].is_null()
                    || expected["binding_watermark"]
                        .as_str()
                        .is_some_and(|wanted| bound.binding_watermark.as_deref() == Some(wanted)))
        }
        _ => false,
    };
    Ok(bound.provider == "claude"
        && bound.target == key["attempt"]["target"]
        && bound.session_id == source.session_id
        && bound.transcript == source.path
        && bound.file == [source.dev, source.ino]
        && bound.offset == entry.offset
        && key["attempt"]["nonce"].as_str() == Some(entry.id.as_str())
        && registration.class_hash == entry.class_hash
        && registration.frame_hash == entry.hash
        && !registration.namespace.is_empty()
        && key["identity"]["sources"]
            .as_array()
            .is_some_and(|s| !s.is_empty())
        && expectation)
}

fn attribute(
    entries: &[Entry],
    blocked: &Blocked,
    rows: Option<&[Taken]>,
    reserved: &HashMap<String, u64>,
) -> (Answers, Answers, HashMap<String, String>) {
    let mut owners = HashMap::new();
    let mut exact: Answers = HashMap::new();
    let mut occupied = HashSet::new();
    for entry in entries {
        let receipts: HashSet<_> = entry
            .events
            .iter()
            .filter(|e| matches!(e.kind.as_str(), "user" | "command"))
            .filter_map(|e| e.row.as_deref())
            .collect();
        if !receipts.is_empty() {
            occupied.insert(entry.id.as_str());
        }
        for uuid in &receipts {
            let decision = if receipts.len() == 1 && entry.append.is_none() {
                owners.insert((*uuid).to_owned(), entry.id.clone());
                Decision::Owned
            } else {
                Decision::Pending("ambiguous_registration")
            };
            exact
                .entry((*uuid).into())
                .and_modify(|(_, _, answer)| *answer = Decision::Pending("ambiguous_registration"))
                .or_insert((entry.offset, vec![entry.class_hash.clone()], decision));
        }
    }
    let from = entries.iter().map(|e| e.offset).min().unwrap_or(0);
    let Some(rows) = rows else {
        return (exact, HashMap::new(), owners);
    };
    let mut free: Vec<_> = entries
        .iter()
        .filter(|e| !occupied.contains(e.id.as_str()))
        .collect();
    free.sort_by_key(|e| e.offset);
    let mut census = HashMap::new();
    for row in rows.iter().filter(|r| r.offset >= from) {
        if exact.contains_key(&row.uuid) {
            continue;
        }
        let matching: Vec<_> = free
            .iter()
            .copied()
            .filter(|e| {
                e.offset <= row.offset
                    && reserved.get(&e.id).is_none_or(|at| row.offset < *at)
                    && row.hashes.contains(&e.class_hash)
            })
            .collect();
        let decision =
            if let Some((_, reason)) = blocked.iter().find(|(h, _)| row.hashes.contains(h)) {
                Decision::Pending(reason)
            } else if matching.iter().any(|e| e.append.is_some())
                || matching.windows(2).any(|p| p[0].offset == p[1].offset)
            {
                Decision::Pending("ambiguous_registration")
            } else if let Some(first) = matching.first() {
                let id = first.id.clone();
                owners.insert(row.uuid.clone(), id.clone());
                free.retain(|e| e.id != id);
                Decision::Owned
            } else {
                Decision::Unowned
            };
        census.insert(row.uuid.clone(), (row.offset, row.hashes.clone(), decision));
    }
    (exact, census, owners)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::services::tui_o::shadow::{SourceRange, binding_reader::source_id_for};
    use serde_json::{Value, json};

    #[test]
    fn notice_selection_materializes_only_the_verified_original() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.jsonl");
        let other = dir.path().join("alternate.jsonl");
        for path in [&original, &other] {
            std::fs::write(path, "").unwrap();
        }
        let registry = v2::Registry::runtime().unwrap();
        let session = "notice-owner-perf";
        let nonce = "73320000000000000000000000000978";
        let prepare = |id: u64, path: &Path, owner: &str, execution: &str, pre: bool| -> Value {
            let source = source_id_for("native", path).unwrap();
            let expectation = if pre {
                json!({"kind":"pre_source","expected_session_id":"native","expected_transcript":path})
            } else {
                json!({"kind":"existing","session_id":"native","transcript":path,
                    "file":[source.dev,source.ino],"offset":0})
            };
            let identity = json!({"primary":id,"queued_generation":5,
                "sources":[{"message_id":id,"queued_generation":5}]});
            let attempt = json!({"nonce":format!("attempt-{id}"),"provider":"claude",
                "target":{"host":"tmux","owner":owner,"root":"/fixture","execution_nonce":execution},
                "source":expectation});
            registry
                .prepare(
                    "namespace",
                    &json!({"identity":identity,"attempt":attempt,
                    "original":{"author_id":7},"payload":{"frame":format!("frame-{id}")}}),
                )
                .unwrap();
            json!({"identity":identity,"attempt":attempt})
        };
        let key = prepare(1, &original, session, nonce, false);
        for id in 2..34 {
            prepare(id, &other, session, nonce, false);
            prepare(id + 100, &original, "another-owner", nonce, false);
        }
        prepare(
            200,
            &original,
            session,
            "73320000000000000000000000000979",
            false,
        );
        prepare(201, &original, session, nonce, true);
        let origin = NoticeOrigin {
            record: SourceRange {
                source: source_id_for("native", &original).unwrap(),
                start: 0,
                end: 1,
            },
            logical_session: session.into(),
            binding_seq: 1,
            execution_nonce: nonce.into(),
        };
        let mut materialized = 0;
        let rows = HistoryRows::read(&path().unwrap(), session).unwrap();
        let (entries, blocked) = candidates(
            &rows,
            &origin,
            7,
            &mut Contexts::new(),
            &mut context_observation::Observations::default(),
            |original| {
                materialized += 1;
                original.materialize()
            },
        )
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, json!(["namespace", key]).to_string());
        assert_eq!(materialized, 1);
        assert_eq!(
            blocked
                .iter()
                .filter(|(_, why)| *why == "registration_source_mismatch")
                .count(),
            32
        );
        assert!(blocked.contains(&(hash("frame-200"), "execution_context_unavailable")));
        assert!(blocked.contains(&(hash("frame-201"), "unbound_pre_source")));
    }
}
