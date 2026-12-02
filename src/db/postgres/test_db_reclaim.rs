//! Reclaims PostgreSQL test databases whose owning test process provably died.
//! Only marked fixtures on an opted-in server are dropped; see `docs/runbooks/orphan-test-database-cleanup.md`.

use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use sqlx::{AssertSqlSafe as SafeSql, PgPool};

use crate::services::process::{ProcessIdentity, ProcessIdentityProbe};

/// Written only by `mark_test_database`; matched with `starts_with`, never `LIKE`.
const MARKER_PREFIX: &str = "agentdesk-test-fixture created_at_unix=";
/// Reserved for in-flight creates; the name carries the server epoch of the CREATE.
const PENDING_PREFIX: &str = "agentdesk_pending_";
const OPT_IN_ENV: &str = "AGENTDESK_TEST_PG_RECLAIM_SERVER";
const DENY_ENV: &str = "AGENTDESK_TEST_PG_RECLAIM_DENY_SERVERS";
const LOG_ENV: &str = "AGENTDESK_TEST_PG_RECLAIM_LOG";
/// Test seam: a child process stops at this create stage until stdin yields a line.
const PAUSE_ENV: &str = "AGENTDESK_TEST_PG_RECLAIM_PAUSE_AT";

/// Never dropped, whatever their comment says.
const PROTECTED_DATABASE_NAMES: [&str; 5] =
    ["postgres", "template0", "template1", "agentdesk", "memento"];
/// A server hosting any of these is operational and is never swept.
const OPERATIONAL_DATABASE_NAMES: [&str; 2] = ["agentdesk", "memento"];
/// The canonical control-plane server, refused even when opted in.
const CANONICAL_SERVER_SYSIDS: [u64; 1] = [7_625_542_565_928_183_939];
/// Per test process, not per server: N processes may drop up to N times this.
const RECLAIM_MAX_DROPS_PER_PROCESS: usize = 8;
/// No new DROP starts after this; one already running may take its own timeout.
const RECLAIM_DROP_BUDGET: Duration = Duration::from_secs(20);

static SWEPT_THIS_PROCESS: AtomicBool = AtomicBool::new(false);

static MARKER_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^agentdesk-test-fixture created_at_unix=([0-9]{1,12})(?: host=([A-Za-z0-9._-]{1,64}) pid=([0-9]{1,10}) start=([0-9]{1,39}|-) lstart=([0-9]{1,39}|-))?$",
    )
    .ok()
});

#[derive(Clone, Debug, PartialEq, Eq)]
struct Owner {
    host: String,
    pid: u32,
    start: Option<u128>,
    lstart: Option<u128>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FixtureRow {
    name: String,
    oid: i64,
    owner_role: i64,
    comment: Option<String>,
    is_template: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    OwnerDead,
    OwnerAlive,
    OwnerUnproven,
    Malformed,
}

#[derive(Clone, Debug)]
struct Classified {
    row: FixtureRow,
    created_at: Option<i64>,
    owner: Option<Owner>,
    verdict: Verdict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    Reclaim,
    ListOnly(&'static str),
}

struct GateInputs<'a> {
    sysid: Option<u64>,
    operational_present: bool,
    opt_in: Option<&'a str>,
    deny: Option<&'a str>,
}

/// Server clock, so hosts sharing one test server agree on every database's age.
async fn server_now_unix(admin_pool: &PgPool) -> Result<i64, String> {
    super::run_test_postgres_sqlx_op(
        "read postgres server clock",
        sqlx::query_scalar::<_, i64>("SELECT extract(epoch FROM clock_timestamp())::bigint")
            .fetch_one(admin_pool),
    )
    .await
}

fn pending_database_name(created_at_unix: i64) -> String {
    format!(
        "{PENDING_PREFIX}{created_at_unix}_{}",
        uuid::Uuid::new_v4().simple()
    )
}

fn valid_host(host: &str) -> bool {
    host != "localhost"
        && (1..=64).contains(&host.len())
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn local_host() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        let host = crate::services::platform::shell::hostname_short();
        (valid_host(&host) && host != "-").then_some(host)
    })
    .as_deref()
}

/// Captured once: on macOS the identity read may spawn `ps`.
fn own_owner() -> &'static Owner {
    static OWN: OnceLock<Owner> = OnceLock::new();
    OWN.get_or_init(|| {
        let pid = std::process::id();
        let identity = ProcessIdentity::capture(pid);
        Owner {
            host: local_host().unwrap_or("-").to_string(),
            pid,
            start: identity.persisted_starttime(),
            lstart: identity.persisted_macos_lstart_hash(),
        }
    })
}

fn marker_text(created_at_unix: i64, owner: &Owner) -> String {
    let field = |value: Option<u128>| value.map_or_else(|| "-".to_string(), |v| v.to_string());
    format!(
        "{MARKER_PREFIX}{created_at_unix} host={} pid={} start={} lstart={}",
        owner.host,
        owner.pid,
        field(owner.start),
        field(owner.lstart)
    )
}

/// `None` means malformed. A v1 marker parses with no owner.
fn parse_marker(comment: &str) -> Option<(i64, Option<Owner>)> {
    let captures = MARKER_RE.as_ref()?.captures(comment)?;
    let created_at = captures.get(1)?.as_str().parse().ok()?;
    let Some(host) = captures.get(2) else {
        return Some((created_at, None));
    };
    let number = |index: usize| match captures.get(index)?.as_str() {
        "-" => Some(None),
        digits => digits.parse::<u128>().ok().map(Some),
    };
    // kill(2) treats 0 and negative pids as process groups.
    let pid = captures
        .get(3)?
        .as_str()
        .parse::<u32>()
        .ok()
        .filter(|pid| (1..=i32::MAX as u32).contains(pid))?;
    let owner = Owner {
        host: host.as_str().to_string(),
        pid,
        start: number(4)?,
        lstart: number(5)?,
    };
    Some((created_at, Some(owner)))
}

fn is_pending_name(name: &str) -> bool {
    name.strip_prefix(PENDING_PREFIX)
        .and_then(|rest| rest.split_once('_'))
        .is_some_and(|(epoch, uuid)| {
            (1..=12).contains(&epoch.len())
                && epoch.bytes().all(|byte| byte.is_ascii_digit())
                && uuid.len() == 32
                && uuid
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

#[cfg(unix)]
fn probe_owner(owner: &Owner) -> ProcessIdentityProbe {
    ProcessIdentity::from_persisted(owner.start, owner.lstart).probe(owner.pid)
}

#[cfg(not(unix))]
fn probe_owner(_owner: &Owner) -> ProcessIdentityProbe {
    ProcessIdentityProbe::ProbeError
}

/// Only a same-host owner whose identity probe says gone or reused is dead; age proves nothing.
fn owner_verdict(
    owner: Option<&Owner>,
    local_host: Option<&str>,
    probe: &impl Fn(&Owner) -> ProcessIdentityProbe,
) -> Verdict {
    let Some(owner) = owner else {
        return Verdict::OwnerUnproven;
    };
    if local_host.is_none_or(|host| host != owner.host) {
        return Verdict::OwnerUnproven;
    }
    match probe(owner) {
        ProcessIdentityProbe::Same => Verdict::OwnerAlive,
        ProcessIdentityProbe::GoneOrReused => Verdict::OwnerDead,
        ProcessIdentityProbe::ProbeError => Verdict::OwnerUnproven,
    }
}

fn classify_row(
    row: &FixtureRow,
    local_host: Option<&str>,
    probe: &impl Fn(&Owner) -> ProcessIdentityProbe,
) -> Classified {
    let (created_at, owner, verdict) = match row.comment.as_deref().map(parse_marker) {
        Some(Some((created_at, owner))) => {
            let verdict = owner_verdict(owner.as_ref(), local_host, probe);
            (Some(created_at), owner, verdict)
        }
        Some(None) => (None, None, Verdict::Malformed),
        None if is_pending_name(&row.name) => (None, None, Verdict::OwnerUnproven),
        None => (None, None, Verdict::Malformed),
    };
    Classified {
        row: row.clone(),
        created_at,
        owner,
        verdict,
    }
}

/// A protected or template database among the rows aborts the whole sweep.
fn classify(
    rows: &[FixtureRow],
    local_host: Option<&str>,
    probe: &impl Fn(&Owner) -> ProcessIdentityProbe,
) -> Result<Vec<Classified>, String> {
    rows.iter()
        .map(|row| {
            if row.is_template || PROTECTED_DATABASE_NAMES.contains(&row.name.as_str()) {
                return Err(format!(
                    "protected database {} listed as a test fixture",
                    row.name
                ));
            }
            Ok(classify_row(row, local_host, probe))
        })
        .collect()
}

fn parse_sysid(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() || value.len() > 20 || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Every refusal is independent of the opt-in; malformed protective input refuses too.
fn decide_gate(inputs: &GateInputs<'_>) -> Gate {
    let Some(sysid) = inputs.sysid else {
        return Gate::ListOnly("ServerIdentityUnreadable");
    };
    if CANONICAL_SERVER_SYSIDS.contains(&sysid) {
        return Gate::ListOnly("DeniedServer");
    }
    if let Some(deny) = inputs.deny {
        match deny.split(',').map(parse_sysid).collect::<Option<Vec<_>>>() {
            None => return Gate::ListOnly("DenyListMalformed"),
            Some(denied) if denied.contains(&sysid) => return Gate::ListOnly("DeniedServer"),
            Some(_) => {}
        }
    }
    if inputs.operational_present {
        return Gate::ListOnly("OperationalDatabasePresent");
    }
    match inputs.opt_in.map(parse_sysid) {
        None => Gate::ListOnly("NotOptedIn"),
        Some(None) => Gate::ListOnly("OptInMalformed"),
        Some(Some(opted)) if opted == sysid => Gate::Reclaim,
        Some(Some(_)) => Gate::ListOnly("OptInMismatch"),
    }
}

/// Oldest owner-dead databases first, capped per process; returns the plan and the deferred count.
fn plan_drops(classified: &[Classified]) -> (Vec<&Classified>, usize) {
    let mut dead: Vec<&Classified> = classified
        .iter()
        .filter(|entry| entry.verdict == Verdict::OwnerDead)
        .collect();
    dead.sort_by(|a, b| (a.created_at, &a.row.name).cmp(&(b.created_at, &b.row.name)));
    let deferred = dead.len().saturating_sub(RECLAIM_MAX_DROPS_PER_PROCESS);
    dead.truncate(RECLAIM_MAX_DROPS_PER_PROCESS);
    (dead, deferred)
}

/// The audit file, shared by every sweeping process through an exclusive lock.
trait AuditFile: Write {
    fn lock(&self) -> std::io::Result<()>;
    fn unlock(&self) -> std::io::Result<()>;
    fn ends_mid_line(&mut self) -> std::io::Result<bool>;
    fn sync_data(&self) -> std::io::Result<()>;
}

impl AuditFile for std::fs::File {
    fn lock(&self) -> std::io::Result<()> {
        std::fs::File::lock(self)
    }
    fn unlock(&self) -> std::io::Result<()> {
        std::fs::File::unlock(self)
    }
    fn ends_mid_line(&mut self) -> std::io::Result<bool> {
        if self.metadata()?.len() == 0 {
            return Ok(false);
        }
        self.seek(SeekFrom::End(-1))?;
        let mut last = [0u8];
        self.read_exact(&mut last)?;
        Ok(last != *b"\n")
    }
    fn sync_data(&self) -> std::io::Result<()> {
        std::fs::File::sync_data(self)
    }
}

struct AuditLog<W> {
    out: W,
}

impl<W: AuditFile> AuditLog<W> {
    /// A line counts as recorded only after lock, whole-line append, flush and sync all succeed.
    fn record(&mut self, line: &serde_json::Value) -> std::io::Result<()> {
        self.out.lock()?;
        let appended = self.append(line);
        let unlocked = self.out.unlock();
        appended.and(unlocked)
    }

    /// One write per line; a line left unterminated by a dead writer is closed first.
    fn append(&mut self, line: &serde_json::Value) -> std::io::Result<()> {
        let mut bytes = if self.out.ends_mid_line()? {
            b"\n".to_vec()
        } else {
            Vec::new()
        };
        bytes.extend_from_slice(line.to_string().as_bytes());
        bytes.push(b'\n');
        self.out.write_all(&bytes)?;
        self.out.flush()?;
        self.out.sync_data()
    }
}

fn open_audit_log(sysid: Option<u64>) -> std::io::Result<AuditLog<std::fs::File>> {
    let path = std::env::var_os(LOG_ENV)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            let server = sysid.map_or_else(|| "unknown".to_string(), |id| id.to_string());
            std::env::temp_dir().join(format!("agentdesk-pg-reclaim-{server}.jsonl"))
        });
    open_audit_log_at(&path)
}

/// Readable too, so a record can see whether the file ends mid-line.
fn open_audit_log_at(path: &std::path::Path) -> std::io::Result<AuditLog<std::fs::File>> {
    let out = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    Ok(AuditLog { out })
}

struct CurrentRow {
    oid: i64,
    owner_role: i64,
    comment: Option<String>,
    is_template: bool,
    has_session: bool,
}

trait ReclaimBackend {
    async fn current(&mut self, name: &str) -> Result<Option<CurrentRow>, String>;
    async fn drop_database(&mut self, name: &str) -> Result<(), String>;
}

struct PgBackend<'a> {
    pool: &'a PgPool,
    label: &'a str,
}

impl ReclaimBackend for PgBackend<'_> {
    async fn current(&mut self, name: &str) -> Result<Option<CurrentRow>, String> {
        let row = super::run_test_postgres_sqlx_op(
            &format!("{} recheck postgres test db {name}", self.label),
            sqlx::query_as::<_, (i64, i64, Option<String>, bool, bool)>(
                "SELECT d.oid::bigint, d.datdba::bigint, shobj_description(d.oid, 'pg_database'),
                        d.datistemplate,
                        EXISTS (SELECT 1 FROM pg_stat_activity a WHERE a.datname = d.datname)
                 FROM pg_database d WHERE d.datname = $1",
            )
            .bind(name)
            .fetch_optional(self.pool),
        )
        .await?;
        Ok(row.map(
            |(oid, owner_role, comment, is_template, has_session)| CurrentRow {
                oid,
                owner_role,
                comment,
                is_template,
                has_session,
            },
        ))
    }

    async fn drop_database(&mut self, name: &str) -> Result<(), String> {
        if !super::is_safe_test_database_name(name) {
            return Err(format!("unsafe postgres test database name {name}"));
        }
        // No FORCE: a database that gained a session fails the DROP instead of losing it.
        super::run_test_postgres_sqlx_op(
            &format!("{} reclaim postgres test db {name}", self.label),
            sqlx::query(SafeSql(format!("DROP DATABASE IF EXISTS \"{name}\""))).execute(self.pool),
        )
        .await
        .map(|_| ())
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Outcome {
    dropped: Vec<String>,
    kept: Vec<String>,
    stopped: Option<String>,
}

/// Rechecks each planned database, records intent durably, then drops; any log or DROP error stops the run.
async fn execute<B: ReclaimBackend, W: AuditFile>(
    plan: &[&Classified],
    sysid: u64,
    log: &mut AuditLog<W>,
    backend: &mut B,
    local_host: Option<&str>,
    probe: &impl Fn(&Owner) -> ProcessIdentityProbe,
    budget: Duration,
) -> Outcome {
    let started = Instant::now();
    let mut outcome = Outcome::default();
    for planned in plan {
        let name = planned.row.name.as_str();
        if started.elapsed() >= budget {
            outcome.stopped = Some("drop time budget spent".to_string());
            break;
        }
        let current = match backend.current(name).await {
            Ok(current) => current,
            Err(error) => {
                outcome.stopped = Some(error);
                break;
            }
        };
        // Same object, still idle, and its owner still provably gone.
        let unchanged = current.is_some_and(|now| {
            now.oid == planned.row.oid
                && now.owner_role == planned.row.owner_role
                && now.comment == planned.row.comment
                && !now.is_template
                && !now.has_session
        }) && classify_row(&planned.row, local_host, probe).verdict
            == Verdict::OwnerDead;
        let entry = |phase: &str, result: &str| {
            serde_json::json!({
                "ts": chrono::Utc::now().to_rfc3339(),
                "phase": phase,
                "server_sysid": sysid.to_string(),
                "datname": name,
                "oid": planned.row.oid,
                "created_at_unix": planned.created_at,
                "owner_host": planned.owner.as_ref().map(|owner| owner.host.as_str()),
                "owner_pid": planned.owner.as_ref().map(|owner| owner.pid),
                "result": result,
            })
        };
        if !unchanged {
            outcome.kept.push(name.to_string());
            if let Err(error) = log.record(&entry("result", "kept: changed since scan")) {
                outcome.stopped = Some(format!("audit log write failed: {error}"));
                break;
            }
            continue;
        }
        if let Err(error) = log.record(&entry("intent", "drop")) {
            outcome.stopped = Some(format!("audit log write failed: {error}"));
            break;
        }
        // The recheck and the intent sync take time too; never start a DROP past the budget.
        if started.elapsed() >= budget {
            let _ = log.record(&entry("result", "not run: drop time budget spent"));
            outcome.stopped = Some("drop time budget spent".to_string());
            break;
        }
        let dropped = backend.drop_database(name).await;
        let result = match &dropped {
            Ok(()) => "dropped".to_string(),
            Err(error) => format!("error: {error}"),
        };
        if dropped.is_ok() {
            outcome.dropped.push(name.to_string());
        }
        if let Err(error) = log.record(&entry("result", &result)) {
            outcome.stopped = Some(format!("audit log write failed: {error}"));
            break;
        }
        if let Err(error) = dropped {
            outcome.stopped = Some(error);
            break;
        }
    }
    outcome
}

/// Writes this process's v2 marker; the creation time is the server epoch.
pub(super) async fn mark_test_database(
    admin_pool: &PgPool,
    database_name: &str,
    created_at_unix: i64,
    label: &str,
) -> Result<(), String> {
    let marker = marker_text(created_at_unix, own_owner());
    let quoted_name = database_name.replace('"', "\"\"");
    let sql = format!("COMMENT ON DATABASE \"{quoted_name}\" IS '{marker}'");
    super::run_test_postgres_sqlx_op(
        &format!("{label} mark postgres test db {database_name}"),
        sqlx::query(SafeSql(sql)).execute(admin_pool),
    )
    .await
    .map(|_| ())
}

fn pause_at(stage: &str, database_name: &str) {
    if std::env::var(PAUSE_ENV).ok().as_deref() != Some(stage) {
        return;
    }
    println!("RECLAIM_CHILD PAUSED {stage} {database_name}");
    let _ = std::io::stdin().read_line(&mut String::new());
}

/// CREATE first uses a reserved pending name. Before COMMENT, that name
/// identifies the fixture; after COMMENT, the marker survives the RENAME.
pub(super) async fn create_marked(
    admin_pool: &PgPool,
    database_name: &str,
    label: &str,
) -> Result<(), String> {
    let created_at = server_now_unix(admin_pool).await?;
    let pending = pending_database_name(created_at);
    let sql = format!("CREATE DATABASE \"{pending}\"");
    super::run_test_postgres_sqlx_op(
        &format!("{label} create postgres test db {database_name}"),
        sqlx::query(SafeSql(sql)).execute(admin_pool),
    )
    .await?;
    pause_at("after_create", &pending);
    let finished = async {
        mark_test_database(admin_pool, &pending, created_at, label).await?;
        pause_at("after_comment", &pending);
        let quoted_name = database_name.replace('"', "\"\"");
        let sql = format!("ALTER DATABASE \"{pending}\" RENAME TO \"{quoted_name}\"");
        super::run_test_postgres_sqlx_op(
            &format!("{label} rename postgres test db {database_name}"),
            sqlx::query(SafeSql(sql)).execute(admin_pool),
        )
        .await
        .map(|_| ())
    }
    .await;
    if finished.is_err() {
        // Only the pending name is ours; a RENAME collision must not touch `database_name`.
        let sql = format!("DROP DATABASE IF EXISTS \"{pending}\"");
        let dropped = super::run_test_postgres_sqlx_op(
            &format!("{label} drop pending postgres test db {pending}"),
            sqlx::query(SafeSql(sql)).execute(admin_pool),
        )
        .await;
        if let Err(error) = dropped {
            tracing::warn!(label, error, "left pending postgres test db for the sweep");
        }
    } else {
        pause_at("after_rename", database_name);
    }
    finished
}

/// Server identity plus whether the server hosts an operational database.
async fn observe_server(admin_pool: &PgPool) -> Result<(Option<u64>, bool), String> {
    let sysid = super::run_test_postgres_sqlx_op(
        "read postgres system identifier",
        sqlx::query_scalar::<_, String>("SELECT system_identifier::text FROM pg_control_system()")
            .fetch_one(admin_pool),
    )
    .await
    .ok()
    .and_then(|value| parse_sysid(&value));
    let operational_present = super::run_test_postgres_sqlx_op(
        "check operational postgres databases",
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = ANY($1))",
        )
        .bind(OPERATIONAL_DATABASE_NAMES.map(str::to_string).to_vec())
        .fetch_one(admin_pool),
    )
    .await?;
    Ok((sysid, operational_present))
}

/// Marked or still-pending databases with no connected session.
async fn list_fixture_rows(admin_pool: &PgPool) -> Result<Vec<FixtureRow>, String> {
    let rows = super::run_test_postgres_sqlx_op(
        "list postgres test fixture dbs",
        sqlx::query_as::<_, (String, i64, i64, Option<String>, bool)>(
            "SELECT d.datname::text, d.oid::bigint, d.datdba::bigint,
                    shobj_description(d.oid, 'pg_database'), d.datistemplate
             FROM pg_database d
             WHERE (starts_with(coalesce(shobj_description(d.oid, 'pg_database'), ''), $1)
                    OR (shobj_description(d.oid, 'pg_database') IS NULL
                        AND starts_with(d.datname, $2)))
               AND NOT EXISTS (SELECT 1 FROM pg_stat_activity a WHERE a.datname = d.datname)
             ORDER BY d.datname",
        )
        .bind(MARKER_PREFIX)
        .bind(PENDING_PREFIX)
        .fetch_all(admin_pool),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(name, oid, owner_role, comment, is_template)| FixtureRow {
            name,
            oid,
            owner_role,
            comment,
            is_template,
        })
        .collect())
}

fn env_value(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn summary(sysid: Option<u64>, classified: &[Classified]) -> String {
    let count = |verdict| {
        classified
            .iter()
            .filter(|entry| entry.verdict == verdict)
            .count()
    };
    format!(
        "pg test db reclaim (per-process, at most {RECLAIM_MAX_DROPS_PER_PROCESS} drops) on server {}: owner-dead {}, unproven {}, alive {}, malformed {}",
        sysid.map_or_else(|| "unknown".to_string(), |id| id.to_string()),
        count(Verdict::OwnerDead),
        count(Verdict::OwnerUnproven),
        count(Verdict::OwnerAlive),
        count(Verdict::Malformed),
    )
}

async fn sweep(admin_pool: &PgPool, label: &str) -> Result<(), String> {
    let (sysid, operational_present) = observe_server(admin_pool).await?;
    let rows = list_fixture_rows(admin_pool).await?;
    if rows.is_empty() {
        return Ok(());
    }
    let classified = classify(&rows, local_host(), &probe_owner)?;
    let (opt_in, deny) = (env_value(OPT_IN_ENV), env_value(DENY_ENV));
    let mut gate = decide_gate(&GateInputs {
        sysid,
        operational_present,
        opt_in: opt_in.as_deref(),
        deny: deny.as_deref(),
    });
    let (plan, deferred) = plan_drops(&classified);
    let mut log = None;
    if gate == Gate::Reclaim && !plan.is_empty() {
        match open_audit_log(sysid) {
            Ok(opened) => log = Some(opened),
            Err(_) => gate = Gate::ListOnly("LogUnavailable"),
        }
    }
    let summary = summary(sysid, &classified);
    let see = "see docs/runbooks/orphan-test-database-cleanup.md";
    match (gate, log, sysid) {
        (Gate::Reclaim, Some(mut log), Some(sysid)) => {
            let mut backend = PgBackend {
                pool: admin_pool,
                label,
            };
            let outcome = execute(
                &plan,
                sysid,
                &mut log,
                &mut backend,
                local_host(),
                &probe_owner,
                RECLAIM_DROP_BUDGET,
            )
            .await;
            eprintln!(
                "{summary}; gate=Reclaim; dropped {:?}, kept {:?}, deferred {deferred}, stopped {:?}; {see}",
                outcome.dropped, outcome.kept, outcome.stopped
            );
        }
        (Gate::ListOnly(reason), _, _) => eprintln!("{summary}; gate={reason}; {see}"),
        (Gate::Reclaim, _, _) => eprintln!("{summary}; gate=Reclaim; nothing to drop"),
    }
    Ok(())
}

/// Best-effort: a failed sweep never fails the fixture that triggered it.
pub(super) async fn reclaim_once_per_process(admin_pool: &PgPool, label: &str) {
    if SWEPT_THIS_PROCESS.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Err(error) = sweep(admin_pool, label).await {
        eprintln!("pg test db reclaim aborted: {error}");
        tracing::warn!(label, error, "postgres test db reclaim sweep failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const LABEL: &str = "db::postgres reclaim tests";

    fn require_pg() -> bool {
        std::env::var("AGENTDESK_REQUIRE_PG").ok().as_deref() == Some("1")
    }

    fn postgres_bin_dir() -> Option<PathBuf> {
        let has_initdb = |dir: &Path| dir.join("initdb").is_file();
        if let Some(found) = std::env::var_os("PATH")
            .and_then(|path| std::env::split_paths(&path).find(|dir| has_initdb(dir)))
        {
            return Some(found);
        }
        let from_pg_config = Command::new("pg_config")
            .arg("--bindir")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()));
        if let Some(dir) = from_pg_config.filter(|dir| has_initdb(dir)) {
            return Some(dir);
        }
        let mut versions: Vec<PathBuf> = std::fs::read_dir("/usr/lib/postgresql")
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path().join("bin"))
            .filter(|dir| has_initdb(dir))
            .collect();
        versions.sort();
        versions.pop()
    }

    fn run_tool(bin: &Path, tool: &str, args: &[&str]) {
        let output = Command::new(bin.join(tool))
            .args(args)
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .output()
            .unwrap_or_else(|error| panic!("{tool} failed to start: {error}"));
        assert!(
            output.status.success(),
            "{tool} {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A throwaway server this test initialised itself; Drop stops and removes exactly this cluster.
    struct OwnCluster {
        bin: PathBuf,
        dir: PathBuf,
        base: String,
    }

    impl OwnCluster {
        fn start() -> Option<Self> {
            let Some(bin) = postgres_bin_dir() else {
                assert!(
                    !require_pg(),
                    "AGENTDESK_REQUIRE_PG=1 but initdb is not installed"
                );
                println!("NOT_RUN: initdb not found; own-cluster reclaim test did nothing");
                return None;
            };
            let dir = std::env::temp_dir()
                .join("agentdesk-pg-reclaim-test")
                .join(format!(
                    "{}-{}",
                    std::process::id(),
                    uuid::Uuid::new_v4().simple()
                ));
            std::fs::create_dir_all(&dir).expect("create cluster dir");
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .and_then(|listener| listener.local_addr())
                .expect("pick a free port")
                .port();
            let cluster = Self {
                bin,
                dir,
                base: format!("postgres://postgres@127.0.0.1:{port}"),
            };
            let data = cluster.dir.join("data");
            let data = data.to_str().expect("utf-8 cluster path").to_string();
            run_tool(
                &cluster.bin,
                "initdb",
                &[
                    "-D",
                    &data,
                    "-U",
                    "postgres",
                    "-A",
                    "trust",
                    "-E",
                    "UTF8",
                    "--locale=C",
                ],
            );
            let options =
                format!("-p {port} -c listen_addresses=127.0.0.1 -c unix_socket_directories=''");
            let log = cluster.dir.join("server.log");
            run_tool(
                &cluster.bin,
                "pg_ctl",
                &[
                    "-D",
                    &data,
                    "-o",
                    &options,
                    "-l",
                    log.to_str().expect("utf-8 log path"),
                    "-w",
                    "start",
                ],
            );
            Some(cluster)
        }
    }

    impl Drop for OwnCluster {
        fn drop(&mut self) {
            let data = self.dir.join("data");
            let _ = Command::new(self.bin.join("pg_ctl"))
                .args([
                    "-D".as_ref(),
                    data.as_os_str(),
                    "-m".as_ref(),
                    "immediate".as_ref(),
                    "-w".as_ref(),
                    "stop".as_ref(),
                ])
                .env("LC_ALL", "C")
                .output();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Routes this thread's fixture connections to the own cluster for the test's lifetime.
    struct BaseOverride(Option<Option<String>>);

    impl Drop for BaseOverride {
        fn drop(&mut self) {
            let previous = self.0.take();
            crate::db::postgres::FIXTURE_BASE_OVERRIDE.with(|slot| {
                slot.replace(previous);
            });
        }
    }

    struct Env {
        admin: PgPool,
        _base: BaseOverride,
        _cluster: OwnCluster,
    }

    async fn own_env() -> Option<Env> {
        let cluster = OwnCluster::start()?;
        let previous = crate::db::postgres::FIXTURE_BASE_OVERRIDE
            .with(|slot| slot.replace(Some(Some(cluster.base.clone()))));
        let base = BaseOverride(previous);
        let admin =
            crate::db::postgres::connect_test_pool(&format!("{}/postgres", cluster.base), LABEL)
                .await
                .expect("connect own cluster");
        Some(Env {
            admin,
            _base: base,
            _cluster: cluster,
        })
    }

    impl Env {
        async fn rows(&self) -> Vec<FixtureRow> {
            list_fixture_rows(&self.admin)
                .await
                .expect("list fixture rows")
        }

        async fn sql(&self, statement: &str) {
            sqlx::query(SafeSql(statement))
                .execute(&self.admin)
                .await
                .unwrap_or_else(|error| panic!("{statement}: {error}"));
        }
    }

    fn fresh_name(tag: &str) -> String {
        format!("agentdesk_reclaim_{tag}_{}", uuid::Uuid::new_v4().simple())
    }

    async fn drop_all(env: &Env, names: &[String]) {
        for name in names {
            env.sql(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
                .await;
        }
    }

    #[tokio::test]
    async fn pg_reclaim_never_targets_unmarked_databases() {
        let Some(env) = own_env().await else { return };
        let plain = fresh_name("plain");
        let foreign = fresh_name("foreign");
        let v1 = fresh_name("v1");
        let malformed = fresh_name("malformed");
        let pending = pending_database_name(1);
        let names = [
            plain.clone(),
            foreign.clone(),
            v1.clone(),
            malformed.clone(),
            pending.clone(),
        ];
        for name in &names {
            env.sql(&format!("CREATE DATABASE \"{name}\"")).await;
        }
        env.sql(&format!(
            "COMMENT ON DATABASE \"{foreign}\" IS 'production data'"
        ))
        .await;
        env.sql(&format!(
            "COMMENT ON DATABASE \"{v1}\" IS '{MARKER_PREFIX}1'"
        ))
        .await;
        env.sql(&format!(
            "COMMENT ON DATABASE \"{malformed}\" IS '{MARKER_PREFIX}1 host=h pid=1 start=- lstart=- x'"
        ))
        .await;

        let rows = env.rows().await;
        let classified = classify(&rows, local_host(), &probe_owner).expect("classify");
        let verdict = |name: &str| {
            classified
                .iter()
                .find(|entry| entry.row.name == name)
                .map(|entry| entry.verdict)
        };
        let (plan, _) = plan_drops(&classified);
        drop_all(&env, &names).await;

        assert_eq!(verdict(&plain), None);
        assert_eq!(verdict(&foreign), None);
        assert_eq!(verdict(&malformed), Some(Verdict::Malformed));
        // Old but ownerless: kept for the manual procedure, never planned.
        assert_eq!(verdict(&v1), Some(Verdict::OwnerUnproven));
        assert_eq!(verdict(&pending), Some(Verdict::OwnerUnproven));
        assert!(plan.is_empty());
    }
}
