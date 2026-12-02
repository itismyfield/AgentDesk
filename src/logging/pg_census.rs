//! Cumulative SQLx event counts across all pools. A simple-query batch is one event.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing::{Event, Span, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

const QUERY_TARGET: &str = "sqlx::query";
const ACQUIRE_TARGET: &str = "sqlx::pool::acquire";
const PATH_TARGET: &str = "agentdesk::pg_census";
const CONN_TARGET: &str = "agentdesk::pg_census::conn";
// Hooks derive the same creation instant within microseconds; distinct connections are further apart.
const CONN_MATCH_NS: u64 = 1_000_000;
const MAX_FINGERPRINTS: usize = 4_096;
const MAX_SUMMARY_BYTES: usize = 128;

static PRODUCTION: OnceLock<Census> = OnceLock::new();

pub fn path(path: &'static str) -> Span {
    tracing::debug_span!(target: PATH_TARGET, "pg_path", path)
}

pub fn record_outcome(path: &'static str, outcome: &'static str) {
    let mut counts = production().counts();
    *counts
        .paths
        .entry(path.into())
        .or_default()
        .outcomes
        .entry(outcome)
        .or_default() += 1;
}

// SQLx gives every pool hook the connection's age, so its creation instant names the connection.
fn conn_key(age: Duration) -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = *EPOCH.get_or_init(Instant::now);
    let created = Instant::now().checked_sub(age).unwrap_or(epoch);
    created.saturating_duration_since(epoch).as_nanos() as u64
}

/// Pool checkout hook. SQLx runs it inside acquire, so the event lands in the caller's path span.
pub(crate) fn checkout(age: Duration, max_lifetime: Option<Duration>) {
    let key = conn_key(age);
    // SQLx closes a connection returned past max_lifetime without calling after_release.
    let expires = max_lifetime.map_or(u64::MAX, |life| key.saturating_add(life.as_nanos() as u64));
    tracing::debug!(target: CONN_TARGET, checkout = key, expires);
}

/// Pool return hook (after_release).
pub(crate) fn checkin(age: Duration) {
    tracing::debug!(target: CONN_TARGET, checkin = conn_key(age));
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
    let census = PRODUCTION.get();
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
    let pressure = pool
        .map(crate::db::postgres::pressure_snapshot)
        .map(|snapshot| {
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
    // Checked-out connections by creation key: (holder path, checked out at, expiry key).
    held: BTreeMap<u64, (Arc<str>, Instant, u64)>,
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
    // Pool connections this path holds now, and total hold time of the returned ones.
    holding: u64,
    hold_us: u64,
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
                meta.target() == PATH_TARGET && meta.name() == "pg_path"
            } else {
                // SQLx probes its query target with enabled! before emitting the event.
                matches!(meta.target(), QUERY_TARGET | ACQUIRE_TARGET | CONN_TARGET)
            }
        }))
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.inner
            .counts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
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

#[derive(Default)]
struct SqlxFields {
    statement: Option<u64>,
    summary: Option<u64>,
    rows_affected: u64,
    rows_returned: u64,
    elapsed_us: u64,
    acquire_wait_us: u64,
    checkout: Option<u64>,
    checkin: Option<u64>,
    expires: u64,
}

impl Visit for SqlxFields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "db.statement" if !value.trim().is_empty() => {
                self.statement = Some(fingerprint(value.trim()));
            }
            "summary" => self.summary = Some(fingerprint(value)),
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "rows_affected" => self.rows_affected = value,
            "rows_returned" => self.rows_returned = value,
            "checkout" => self.checkout = Some(value),
            "checkin" => self.checkin = Some(value),
            "expires" => self.expires = value,
            _ => {}
        }
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        let us = (value * 1_000_000.0) as u64;
        match field.name() {
            "elapsed_secs" => self.elapsed_us = us,
            "acquired_after_secs" => self.acquire_wait_us = us,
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
            span.extensions_mut().insert(path);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let path = ctx.event_scope(event).and_then(|mut scope| {
            scope.find_map(|span| span.extensions().get::<PgPath>().map(|path| path.0.clone()))
        });
        let path = path.unwrap_or_else(|| self.inner.unscoped.clone());
        let mut fields = SqlxFields::default();
        event.record(&mut fields);
        let mut counts = self.counts();
        if event.metadata().target() == CONN_TARGET {
            let Counts { paths, held, .. } = &mut *counts;
            let now = conn_key(Duration::ZERO);
            held.retain(|_, (path, _, expires)| {
                let live = *expires > now;
                if !live {
                    let row = paths.entry(path.clone()).or_default();
                    row.holding = row.holding.saturating_sub(1);
                }
                live
            });
            if let Some(key) = fields.checkout {
                // A key already held is a checkout whose return was never seen.
                if let Some((stale, ..)) =
                    held.insert(key, (path.clone(), Instant::now(), fields.expires))
                {
                    let row = paths.entry(stale).or_default();
                    row.holding = row.holding.saturating_sub(1);
                }
                paths.entry(path).or_default().holding += 1;
            } else if let Some(key) = fields.checkin {
                let nearest = held
                    .range(key.saturating_sub(CONN_MATCH_NS)..=key.saturating_add(CONN_MATCH_NS))
                    .min_by_key(|(held, _)| held.abs_diff(key))
                    .map(|(held, _)| *held);
                if let Some((path, since, _)) = nearest.and_then(|key| held.remove(&key)) {
                    let row = paths.entry(path).or_default();
                    row.holding = row.holding.saturating_sub(1);
                    row.hold_us = row
                        .hold_us
                        .saturating_add(since.elapsed().as_micros() as u64);
                }
            }
            return;
        }
        let path = counts.paths.entry(path).or_default();

        if event.metadata().target() == ACQUIRE_TARGET {
            path.acquires = path.acquires.saturating_add(1);
            path.acquire_wait_us = path.acquire_wait_us.saturating_add(fields.acquire_wait_us);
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::logging::{intake_timing, test_capture};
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

    // #8468 review P1-1/P1-2: every pool checkout, not just wrapped ones, names its holder path,
    // and hosted lookups keep their caller's path.
    #[tokio::test(flavor = "current_thread")]
    async fn census_attributes_plain_pool_checkouts_to_the_caller_path() {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedLookupKey, load_hosted_execution_pg,
        };
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate_with_max_connections(2).await;
        let census = Census::new(4_096);
        test_capture::pin_callsite_interest();
        let default =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(census.layer()));
        let row = |path: &str| serde_json::to_value(census.snapshot().paths.get(path)).unwrap();

        let held = pool
            .acquire()
            .instrument(path("test.holder"))
            .await
            .unwrap();
        let holding = row("test.holder")["holding"].clone();
        drop(held);
        let returned = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while row("test.holder")["holding"] != json!(0) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .is_ok();

        load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey("missing"))
            .instrument(path("test.caller"))
            .await;
        let hosted_row = census
            .snapshot()
            .paths
            .contains_key("hosted_execution.load");
        let caller = row("test.caller")["statements"].as_u64().unwrap_or(0) > 0;
        assert_eq!(
            (holding, returned, hosted_row, caller),
            (json!(1), true, false, true)
        );
        drop(default);
        pool.close().await;
        db.drop().await;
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
