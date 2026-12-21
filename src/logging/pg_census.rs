//! Cumulative SQLx event counts across all pools. A simple-query batch is one event.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use super::intake_timing;
use crate::db::postgres::backpressure::{PressureSnapshot, pressure_snapshot};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

const QUERY_TARGET: &str = "sqlx::query";
const ACQUIRE_TARGET: &str = "sqlx::pool::acquire";
const MAX_FINGERPRINTS: usize = 4_096;
const MAX_SUMMARY_BYTES: usize = 128;
// Four minutes of history at the one-second sampling period.
const MAX_SAMPLES: usize = 240;
const SAMPLE_PERIOD: Duration = Duration::from_secs(1);

static PRODUCTION: OnceLock<Census> = OnceLock::new();

mod path_context {
    pub(super) const PATH_TARGET: &str = "agentdesk::pg_census";

    tokio::task_local!(pub static PRESENCE_READER: &'static str);

    pub fn path(path: &'static str) -> tracing::Span {
        tracing::debug_span!(target: PATH_TARGET, "pg_path", path)
    }
}

pub use path_context::{PRESENCE_READER, path};

pub fn record_outcome(path: &'static str, outcome: &'static str) {
    production().counts().record_outcome(path, outcome);
}

pub fn record_owner_refresh(
    path: &'static str,
    outcome: &'static str,
    pool_wait_us: u64,
    execution_us: Option<u64>,
) {
    let mut counts = production().counts();
    counts.record_outcome(path, outcome);
    let counts = &mut counts.owner_refresh;
    let timed_out = u64::from(outcome == "timeout");
    counts.attempts += 1;
    counts.pool_wait_us += pool_wait_us;
    if let Some(execution_us) = execution_us {
        counts.executions += 1;
        counts.execution_us += execution_us;
        counts.execution_timeouts += timed_out;
    } else {
        counts.pool_timeouts += timed_out;
    }
}

/// Runs `work` while sampling the runtime pool on its own timer. Sampling never borrows a
/// connection, so samples keep landing while `work` waits in acquire. SQLx 0.9 exposes no waiter count.
pub async fn sampling_pool_while<T>(pool: &PgPool, work: impl Future<Output = T>) -> T {
    production().sample_while(pool, SAMPLE_PERIOD, work).await
}

pub fn register_runtime_pool(pool: &PgPool) {
    production().counts().select_pool(pool_key(pool));
}

pub fn record_yield(pool: &PgPool, snapshot: PressureSnapshot) {
    production().record_yield(pool_key(pool), snapshot);
}

// Clones of one pool share its connect options; a separately opened pool does not.
fn pool_key(pool: &PgPool) -> usize {
    Arc::as_ptr(&pool.connect_options()) as usize
}

fn production() -> &'static Census {
    PRODUCTION.get_or_init(|| Census::new(MAX_FINGERPRINTS))
}

pub(super) fn layer<S>() -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    production().layer()
}

pub fn health_json(pool: Option<&PgPool>) -> Value {
    census_json(PRODUCTION.get(), pool)
}

fn census_json(census: Option<&Census>, pool: Option<&PgPool>) -> Value {
    let counts = census.map(Census::snapshot);
    let sql = counts.as_ref().map(|counts| {
        counts
            .sql
            .iter()
            .map(|(key, row)| (format!("{key:016x}"), row))
            .collect::<BTreeMap<_, _>>()
    });
    let paths = counts.as_ref().map(|counts| {
        counts
            .paths
            .iter()
            .map(|(path, row)| (path.as_ref(), row))
            .collect::<BTreeMap<_, _>>()
    });
    let sampled = counts
        .as_ref()
        .filter(|c| Some(c.sampled_pool) == pool.map(pool_key));
    let pressure = pool.map(pressure_snapshot).map(|snapshot| {
        json!({
            "pool_size": snapshot.pool_size,
            "pool_idle": snapshot.pool_idle,
            "pool_max": snapshot.pool_max,
            "effective_reserve": snapshot.effective_reserve,
        })
    });
    json!({
        "census_started_at": census.map(|census| census.inner.started_at),
        "boot_incarnation": &crate::services::process_boot::initialize().id,
        "sql": sql,
        "paths": paths,
        "overflow_events": counts.as_ref().map(|counts| counts.overflow_events),
        "pressure_snapshot": pressure,
        "pool_samples": sampled.map(|counts| &counts.samples),
        "last_yield": sampled.and_then(|counts| counts.last_yield.as_ref()),
        "owner_refresh": counts.as_ref().map(|counts| counts.owner_refresh).unwrap_or_default(),
    })
}

#[derive(Clone)]
struct Census {
    inner: Arc<Inner>,
}

struct Inner {
    started_at: DateTime<Utc>,
    max_fingerprints: usize,
    unscoped: Arc<str>,
    counts: Mutex<Counts>,
}

#[derive(Clone, Default)]
struct Counts {
    sql: HashMap<u64, SqlCounts>,
    paths: HashMap<Arc<str>, PathCounts>,
    overflow_events: u64,
    owner_refresh: OwnerRefreshCounts,
    // Live pg_path spans per path: callers that are waiting for or using a connection.
    open: HashMap<Arc<str>, u64>,
    // Samples and the yield stack belong to this pool; health drops them for any other pool.
    sampled_pool: usize,
    samples: VecDeque<Value>,
    yielding: bool,
    last_yield: Option<Value>,
}

impl Counts {
    fn select_pool(&mut self, pool: usize) {
        if self.sampled_pool != pool {
            (self.sampled_pool, self.yielding, self.last_yield) = (pool, false, None);
            self.samples.clear();
        }
    }

    fn record_outcome(&mut self, path: &'static str, outcome: &'static str) {
        *self
            .paths
            .entry(path.into())
            .or_default()
            .outcomes
            .entry(outcome)
            .or_default() += 1;
    }
}

#[derive(Clone, Copy, Default, Serialize)]
struct OwnerRefreshCounts {
    attempts: u64,
    executions: u64,
    pool_wait_us: u64,
    execution_us: u64,
    pool_timeouts: u64,
    execution_timeouts: u64,
}

#[derive(Clone, Default, Serialize)]
struct SqlCounts {
    summary: String,
    calls: u64,
    // SQLx also reports no rows when a statement errors or is cancelled before its first row.
    zero_rows: u64,
    elapsed_us: u64,
}

#[derive(Clone, Default, Serialize)]
struct PathCounts {
    statements: u64,
    acquires: u64,
    // SQLx measures the complete successful acquire, including a ping or a new connection.
    acquire_wait_us: u64,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    outcomes: BTreeMap<&'static str, u64>,
}

impl Census {
    fn new(max_fingerprints: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                started_at: Utc::now(),
                max_fingerprints,
                unscoped: Arc::from("unscoped"),
                counts: Mutex::default(),
            }),
        }
    }

    fn layer<S>(&self) -> impl Layer<S>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        self.clone().with_filter(filter_fn(|meta| {
            if meta.is_span() {
                meta.target() == path_context::PATH_TARGET && meta.name() == "pg_path"
                    || intake_timing::is_trace_span(meta)
            } else {
                // SQLx probes its query target with enabled! before emitting the event.
                matches!(meta.target(), QUERY_TARGET | ACQUIRE_TARGET)
            }
        }))
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.inner
            .counts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    async fn sample_while<T>(
        &self,
        pool: &PgPool,
        period: Duration,
        work: impl Future<Output = T>,
    ) -> T {
        let mut work = pin!(work);
        let mut ticks = tokio::time::interval(period);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                output = &mut work => return output,
                _ = ticks.tick() => {
                    self.sample(pool_key(pool), pressure_snapshot(pool));
                }
            }
        }
    }

    fn record_yield(&self, pool: usize, snapshot: PressureSnapshot) {
        let mut counts = self.counts();
        if counts.sampled_pool == 0 || counts.sampled_pool == pool {
            counts.sampled_pool = pool;
            Self::write_yield(&mut counts, snapshot);
        }
    }

    fn write_yield(counts: &mut Counts, snapshot: PressureSnapshot) {
        let open = counts.open.iter().filter(|(_, open)| **open > 0);
        let mut open_paths: Vec<_> = open.map(|(path, &n)| (path.clone(), n)).collect();
        open_paths.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        // Caller attribution approximates from open pg_path spans, not from acquire state.
        // Process-wide live caller paths, most open first.
        counts.last_yield = Some(json!({
            "sampled_at": Utc::now(),
            "size": snapshot.pool_size,
            "idle": snapshot.pool_idle,
            "in_flight": snapshot.in_flight(),
            "open_paths": open_paths,
        }));
    }

    fn sample(&self, pool: usize, snapshot: PressureSnapshot) {
        let mut counts = self.counts();
        counts.select_pool(pool);
        let yielding = snapshot.should_yield();
        if yielding && !counts.yielding {
            Self::write_yield(&mut counts, snapshot);
        }
        counts.yielding = yielding;
        if counts.samples.len() == MAX_SAMPLES {
            counts.samples.pop_front();
        }
        counts.samples.push_back(json!({
            "sampled_at": Utc::now(),
            "size": snapshot.pool_size,
            "idle": snapshot.pool_idle,
            "max": snapshot.pool_max,
        }));
    }

    fn snapshot(&self) -> Counts {
        self.counts().clone()
    }
}

struct PgPath(Arc<str>);

#[derive(Default)]
struct PathField(Option<PgPath>);

impl Visit for PathField {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "path" {
            self.0 = Some(PgPath(Arc::from(value)));
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

/// SQLx sends `begin()`'s BEGIN without a query event, so `transaction_keyword` sees COMMIT,
/// ROLLBACK and explicitly executed transaction statements.
#[derive(Default)]
pub(super) struct SqlxEventFields {
    statement: Option<u64>,
    summary: Option<u64>,
    pub(super) transaction_keyword: bool,
    rows_affected: u64,
    rows_returned: u64,
    elapsed_us: u64,
    pub(super) acquire_wait_us: Option<u64>,
}

impl Visit for SqlxEventFields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "db.statement" if !value.trim().is_empty() => {
                self.statement = Some(fingerprint(value.trim()));
            }
            "summary" => {
                self.summary = Some(fingerprint(value));
                let head = value.split_whitespace().next().unwrap_or_default();
                self.transaction_keyword = ["BEGIN", "COMMIT", "ROLLBACK", "START"]
                    .iter()
                    .any(|keyword| head.eq_ignore_ascii_case(keyword));
            }
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "rows_affected" => self.rows_affected = value,
            "rows_returned" => self.rows_returned = value,
            _ => {}
        }
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        let us = (value * 1_000_000.0) as u64;
        match field.name() {
            "elapsed_secs" => self.elapsed_us = us,
            "acquired_after_secs" => self.acquire_wait_us = Some(us),
            _ => {}
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

fn fingerprint(value: &str) -> u64 {
    // Keep the same key across processes so window deltas can be combined across nodes.
    let hash = blake3::hash(value.as_bytes());
    let mut first = [0; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    u64::from_be_bytes(first)
}

#[derive(Default)]
struct Summary(String);

impl Visit for Summary {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "summary" {
            let value = &value[..value.floor_char_boundary(MAX_SUMMARY_BYTES.min(value.len()))];
            self.0 = value
                .trim_end_matches(" …")
                .split_whitespace()
                .take(4)
                .collect::<Vec<_>>()
                .join(" ");
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

impl<S> Layer<S> for Census
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut path = PathField::default();
        attrs.record(&mut path);
        if let (Some(path), Some(span)) = (path.0, ctx.span(id)) {
            *self.counts().open.entry(path.0.clone()).or_default() += 1;
            span.extensions_mut().insert(path);
        }
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else { return };
        if let Some(PgPath(path)) = span.extensions().get::<PgPath>() {
            let mut counts = self.counts();
            counts
                .open
                .entry(path.clone())
                .and_modify(|open| *open -= 1);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut fields = SqlxEventFields::default();
        event.record(&mut fields);
        let query = event.metadata().target() == QUERY_TARGET;
        let (mut path, mut trace) = (None, None);
        for span in ctx.event_scope(event).into_iter().flatten() {
            let extensions = span.extensions();
            path = path.or_else(|| extensions.get::<PgPath>().map(|path| path.0.clone()));
            trace = trace.or_else(|| extensions.get::<intake_timing::TraceRef>().cloned());
        }
        if let Some(trace) = trace {
            trace.count_sqlx(query, &fields);
        }
        let path = path.unwrap_or_else(|| self.inner.unscoped.clone());
        let mut counts = self.counts();
        let path = counts.paths.entry(path).or_default();

        if !query {
            path.acquires = path.acquires.saturating_add(1);
            path.acquire_wait_us = path
                .acquire_wait_us
                .saturating_add(fields.acquire_wait_us.unwrap_or_default());
            return;
        }

        path.statements = path.statements.saturating_add(1);
        let fingerprint = fields.statement.or(fields.summary).unwrap_or_default();
        let has_room = counts.sql.len() < self.inner.max_fingerprints;
        let row = match counts.sql.entry(fingerprint) {
            Entry::Occupied(row) => row.into_mut(),
            Entry::Vacant(row) if has_room => {
                let mut summary = Summary::default();
                event.record(&mut summary);
                row.insert(SqlCounts {
                    summary: summary.0,
                    ..SqlCounts::default()
                })
            }
            Entry::Vacant(_) => {
                counts.overflow_events = counts.overflow_events.saturating_add(1);
                return;
            }
        };
        row.calls = row.calls.saturating_add(1);
        row.zero_rows = row.zero_rows.saturating_add(u64::from(
            fields.rows_affected == 0 && fields.rows_returned == 0,
        ));
        row.elapsed_us = row.elapsed_us.saturating_add(fields.elapsed_us);
    }
}

/// Census reads for tests in crates that reach this module through `test-support`.
#[cfg(any(test, feature = "test-support"))]
pub mod test_access {
    use super::Census;
    use tracing_subscriber::layer::SubscriberExt as _;

    /// Pool acquires by census path, for futures run under the returned dispatch.
    pub fn acquire_census() -> (tracing::Dispatch, impl Fn(&str) -> u64) {
        path_census(|row| row.acquires)
    }

    pub fn statement_census() -> (tracing::Dispatch, impl Fn(&str) -> u64) {
        path_census(|row| row.statements)
    }

    fn path_census(
        count: fn(&super::PathCounts) -> u64,
    ) -> (tracing::Dispatch, impl Fn(&str) -> u64) {
        let census = Census::new(4_096);
        crate::logging::test_capture::pin_callsite_interest();
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(census.layer()));
        let counts = move |path: &str| census.snapshot().paths.get(path).map_or(0, count);
        (dispatch, counts)
    }

    /// A pool whose acquires reach the census, as the service pool's do.
    pub async fn census_pool(url: &str, max_connections: u32) -> sqlx::PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(max_connections)
            .acquire_time_level(log::LevelFilter::Debug)
            .connect(url)
            .await
            .expect("connect census pool")
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::logging::{intake_timing, test_capture};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use sqlx::postgres::PgPoolOptions;
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use tracing::Instrument as _;
    use tracing::instrument::WithSubscriber as _;
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::fmt::writer::MakeWriter;
    use tracing_subscriber::layer::SubscriberExt as _;

    pub(crate) async fn count_statements<T>(future: impl Future<Output = T>) -> (T, u64) {
        const PATH: &str = "owner_cleanup.advance_pending";
        let census = Census::new(4_096);
        test_capture::pin_callsite_interest();
        let result = async { future.instrument(path(PATH)).await }
            .with_subscriber(tracing_subscriber::registry().with(census.layer()))
            .await;
        let statements = census
            .snapshot()
            .paths
            .get(PATH)
            .map_or(0, |row| row.statements);
        (result, statements)
    }

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Lines {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn census_counts_each_statement_by_sql_and_path() {
        const X: &str = "SELECT $1::int4 WHERE $1 > 0";
        const Y: &str = "SELECT $1::int4 WHERE $1 < 0";
        let db = TestPostgresDb::create().await;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_time_level(log::LevelFilter::Debug)
            .connect(&db.database_url)
            .await
            .unwrap();
        let census = Census::new(4_096);
        let lines = Lines::default();
        let fmt = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(lines.clone())
            .with_filter(EnvFilter::new(crate::logging::DEFAULT_TRACING_DIRECTIVE));
        test_capture::pin_callsite_interest();
        let default = tracing::subscriber::set_default(
            tracing_subscriber::registry()
                .with(fmt)
                .with(intake_timing::layer())
                .with(census.layer()),
        );

        async {
            let trace = intake_timing::begin(1, Instant::now());
            async {
                for sql in [X, X, Y] {
                    sqlx::query(sqlx::AssertSqlSafe(sql))
                        .bind(1)
                        .fetch_optional(&pool)
                        .await
                        .unwrap();
                }
            }
            .instrument(trace.clone())
            .await;
            trace.in_scope(|| intake_timing::settle(None));
        }
        .instrument(path("a"))
        .await;
        sqlx::query(X).bind(1).fetch_one(&pool).await.unwrap();

        let counts = census.snapshot();
        drop(default);
        pool.close().await;
        db.drop().await;

        assert_eq!(
            counts.sql.len(),
            2,
            "the SQLs share the same four-word summary"
        );
        let calls = counts
            .sql
            .values()
            .map(|row| (row.calls, row.zero_rows))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(calls, BTreeMap::from([(1, 1), (3, 0)]));
        for row in counts.sql.values() {
            assert_eq!(row.summary, "SELECT $1::int4 WHERE $1");
        }
        let a = &counts.paths["a"];
        let unscoped = &counts.paths["unscoped"];
        assert_eq!((a.statements, a.acquires), (3, 3));
        assert_eq!((unscoped.statements, unscoped.acquires), (1, 1));
        let output = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        let timing = output
            .lines()
            .find(|line| line.contains("[intake-timing]"))
            .unwrap();
        assert_eq!(intake_timing::tests::field(timing, "db_ops"), "3");
        assert_eq!(intake_timing::tests::field(timing, "acquires"), "3");
        assert!(!output.contains("sqlx::query"), "{output}");
        assert!(!output.contains("sqlx::pool::acquire"), "{output}");
    }

    // Health output contract: pool samples and the yield stack cover only the pool health reads.
    #[tokio::test(flavor = "current_thread")]
    async fn census_health_reports_runtime_pool_samples_and_yield_stack() {
        let census = Census::new(16);
        test_capture::pin_callsite_interest();
        let _default =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(census.layer()));
        let lazy = || {
            PgPoolOptions::new()
                .max_connections(2)
                .connect_lazy("postgres://localhost/census")
                .unwrap()
        };
        let (runtime, bridge) = (lazy(), lazy());
        let _holder = path("test.holder");
        let snapshot = |pool_idle| PressureSnapshot {
            pool_size: 2,
            pool_idle,
            pool_max: 2,
            effective_reserve: 1,
        };
        census.sample(pool_key(&bridge), snapshot(2));
        census.sample(pool_key(&runtime), snapshot(0));

        let json = census_json(Some(&census), Some(&runtime));
        let sample = &json["pool_samples"][0];
        assert_eq!(
            (
                json["pool_samples"].as_array().map(Vec::len),
                [&sample["size"], &sample["idle"], &sample["max"]],
                sample["sampled_at"].is_string(),
                &json["last_yield"]["in_flight"],
                &json["last_yield"]["open_paths"],
                json["last_yield"]["sampled_at"].is_string(),
            ),
            (
                Some(1),
                [&json!(2), &json!(0), &json!(2)],
                true,
                &json!(2),
                &json!([["test.holder", 1]]),
                true,
            )
        );
        let other = census_json(Some(&census), Some(&bridge));
        assert_eq!(
            (&other["pool_samples"], &other["last_yield"]),
            (&Value::Null, &Value::Null)
        );
    }

    // Pool sampling continues while the drain waits for a connection.
    #[tokio::test(flavor = "current_thread")]
    async fn census_samples_pool_while_drain_waits_for_a_connection() {
        let db = TestPostgresDb::create().await;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&db.database_url)
            .await
            .unwrap();
        let census = Census::new(16);
        let exhausted = |census: &Census| {
            let samples = census.snapshot().samples;
            let busy =
                |sample: &&Value| (&sample["size"], &sample["idle"]) == (&json!(1), &json!(0));
            samples.iter().filter(busy).count()
        };
        let held = pool.acquire().await.unwrap();
        // Release only once the waiting drain has been sampled, not after a fixed delay.
        let release = async {
            while exhausted(&census) < 5 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            drop(held);
        };
        let drain = census.sample_while(&pool, std::time::Duration::from_millis(20), async {
            pool.acquire().await.map(drop)
        });
        let ((), acquired) = await_within(async { tokio::join!(release, drain) }, WAIT_CAP).await;
        acquired.unwrap();
        pool.close().await;
        db.drop().await;
        assert!(exhausted(&census) >= 5);
    }

    // A gate yield whose burst clears before the next timer sample keeps last_yield.
    #[tokio::test(flavor = "current_thread")]
    async fn census_keeps_gate_yield_when_pool_frees_before_next_sample() {
        let db = TestPostgresDb::create().await;
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .connect(&db.database_url)
            .await
            .unwrap();
        let census = Census::new(16);
        let key = pool_key(&pool);
        let snap = |pool: &PgPool| PressureSnapshot {
            effective_reserve: 1,
            ..crate::db::postgres::pressure_snapshot(pool)
        };
        census.sample(key, snap(&pool));
        let held = [pool.acquire().await.unwrap(), pool.acquire().await.unwrap()];
        let burst = snap(&pool);
        assert!(burst.should_yield());
        census.record_yield(key, burst);
        // Closing returns both slots synchronously; a plain drop returns them on a spawned task.
        for conn in held {
            conn.close().await.unwrap();
        }
        let after = snap(&pool);
        assert!(!after.should_yield());
        census.sample(key, after);

        let json = census_json(Some(&census), Some(&pool));
        pool.close().await;
        db.drop().await;
        assert_eq!(
            (&json["last_yield"]["size"], &json["last_yield"]["idle"]),
            (&json!(2), &json!(0)),
            "{json}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn runtime_gate_keeps_short_yield_and_ignores_another_pool_pg() {
        use crate::db::postgres::{background_should_yield, connect};

        const CHILD: &str = "ADK_PG_CENSUS_YIELD_FIXTURE";
        const NAME: &str =
            "logging::pg_census::tests::runtime_gate_keeps_short_yield_and_ignores_another_pool_pg";
        let Ok(url) = std::env::var(CHILD) else {
            let db = TestPostgresDb::create().await;
            let output = await_within(
                tokio::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", NAME, "--nocapture"])
                    .env(CHILD, &db.database_url)
                    .env("DATABASE_URL", &db.database_url)
                    .kill_on_drop(true)
                    .output(),
                WAIT_CAP,
            )
            .await
            .unwrap();
            db.drop().await;
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("test result: ok. 1 passed;"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };

        let mut config = crate::config::Config::default();
        config.database.enabled = true;
        config.database.pool_max = 3;
        config.database.foreground_reserve = 1;
        let runtime = connect(&config).await.unwrap().unwrap();
        let other = test_access::census_pool(&url, 2).await;
        test_capture::pin_callsite_interest();
        let _subscriber =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(layer()));

        let held = other.acquire().await.unwrap();
        assert!(background_should_yield(&other));
        register_runtime_pool(&runtime);
        assert!(background_should_yield(&other));
        let first = runtime.acquire().await.unwrap();
        let second = runtime.acquire().await.unwrap();
        assert!(path("test.holder").in_scope(|| background_should_yield(&runtime)));
        first.close().await.unwrap();
        second.close().await.unwrap();
        assert!(!background_should_yield(&runtime));
        let burst = health_json(Some(&runtime));
        assert_eq!(burst["pool_samples"], json!([]));
        assert_eq!(
            burst["last_yield"]["open_paths"],
            json!([["test.holder", 1]])
        );

        tokio::time::pause();
        sampling_pool_while(&runtime, tokio::time::sleep(SAMPLE_PERIOD / 2)).await;
        tokio::time::resume();
        let sampled = health_json(Some(&runtime));
        assert_eq!(sampled["pool_samples"].as_array().map(Vec::len), Some(1));
        assert_eq!(sampled["last_yield"], burst["last_yield"]);

        assert!(background_should_yield(&other));
        let after = health_json(Some(&runtime));
        assert_eq!(after["pool_samples"], sampled["pool_samples"]);
        assert_eq!(after["last_yield"], burst["last_yield"]);
        assert!(health_json(Some(&other))["last_yield"].is_null());
        held.close().await.unwrap();
        other.close().await;
        runtime.close().await;
    }

    #[test]
    fn census_counts_overflow_beyond_cap() {
        let census = Census::new(4);
        test_capture::pin_callsite_interest();
        tracing::subscriber::with_default(
            tracing_subscriber::registry().with(census.layer()),
            || {
                for sql in [
                    "SELECT 1", "SELECT 2", "SELECT 3", "SELECT 4", "SELECT 5", "SELECT 1",
                ] {
                    tracing::debug!(target: "sqlx::query", summary = sql, db.statement = "", rows_returned = 1_u64, elapsed_secs = 0.0025);
                }
            },
        );

        let counts = census.snapshot();
        assert_eq!(counts.overflow_events, 1);
        assert_eq!(counts.sql.len(), 4);
        let calls = counts
            .sql
            .values()
            .map(|row| (row.summary.as_str(), row.calls))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            calls,
            BTreeMap::from([
                ("SELECT 1", 2),
                ("SELECT 2", 1),
                ("SELECT 3", 1),
                ("SELECT 4", 1)
            ])
        );
        for row in counts.sql.values() {
            assert_eq!(row.elapsed_us, row.calls * 2_500);
        }
        assert_eq!(counts.paths["unscoped"].statements, 6);
    }
}
