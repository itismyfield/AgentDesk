use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use sqlx::{AssertSqlSafe as SafeSql, PgPool};

use crate::services::process::{ProcessIdentity, ProcessIdentityProbe};

const MARKER_PREFIX: &str = "agentdesk-test-fixture created_at_unix=";
const PENDING_PREFIX: &str = "agentdesk_pending_";
const OPT_IN_ENV: &str = "AGENTDESK_TEST_PG_RECLAIM_SERVER";
const DENY_ENV: &str = "AGENTDESK_TEST_PG_RECLAIM_DENY_SERVERS";
const LOG_ENV: &str = "AGENTDESK_TEST_PG_RECLAIM_LOG";

const PROTECTED_DATABASE_NAMES: [&str; 5] =
    ["postgres", "template0", "template1", "agentdesk", "memento"];
const OPERATIONAL_DATABASE_NAMES: [&str; 2] = ["agentdesk", "memento"];
const CANONICAL_SERVER_SYSIDS: [u64; 1] = [7_625_542_565_928_183_939];
const RECLAIM_MAX_DROPS_PER_PROCESS: usize = 8;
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

pub(super) async fn server_now_unix(admin_pool: &PgPool) -> Result<i64, String> {
    super::run_test_postgres_sqlx_op(
        "read postgres server clock",
        sqlx::query_scalar::<_, i64>("SELECT extract(epoch FROM clock_timestamp())::bigint")
            .fetch_one(admin_pool),
    )
    .await
}

pub(super) fn pending_database_name(created_at_unix: i64) -> String {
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
    fn record(&mut self, line: &serde_json::Value) -> std::io::Result<()> {
        self.out.lock()?;
        let appended = self.append(line);
        let unlocked = self.out.unlock();
        appended.and(unlocked)
    }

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

    const LABEL: &str = "db::postgres reclaim tests";
    const HOST: &str = "reclaim-host";

    fn owner(host: &str, pid: u32) -> Owner {
        Owner {
            host: host.to_string(),
            pid,
            start: Some(7),
            lstart: None,
        }
    }

    fn row(name: &str, comment: Option<String>) -> FixtureRow {
        FixtureRow {
            name: name.to_string(),
            oid: 1,
            owner_role: 10,
            comment,
            is_template: false,
        }
    }

    fn v2(created_at: i64, owner: &Owner) -> Option<String> {
        Some(marker_text(created_at, owner))
    }

    fn verdict_of(row: &FixtureRow, probe: impl Fn(&Owner) -> ProcessIdentityProbe) -> Verdict {
        classify_row(row, Some(HOST), &probe).verdict
    }

    #[test]
    fn reclaim_classify_owner_identity() {
        let gone = |_: &Owner| ProcessIdentityProbe::GoneOrReused;
        let unreachable = |_: &Owner| -> ProcessIdentityProbe { panic!("must not probe") };
        for created_at in [0, 4_000_000_000] {
            let dead = row("fx_dead", v2(created_at, &owner(HOST, 41)));
            assert_eq!(verdict_of(&dead, gone), Verdict::OwnerDead);
        }
        let marked = row("fx", v2(0, &owner(HOST, 41)));
        assert_eq!(
            verdict_of(&marked, |_| ProcessIdentityProbe::Same),
            Verdict::OwnerAlive
        );
        assert_eq!(
            verdict_of(&marked, |_| ProcessIdentityProbe::ProbeError),
            Verdict::OwnerUnproven
        );
        let foreign = row("fx", v2(0, &owner("other-host", 41)));
        assert_eq!(verdict_of(&foreign, unreachable), Verdict::OwnerUnproven);
        let unknown_host = row("fx", v2(0, &owner("-", 41)));
        assert_eq!(
            verdict_of(&unknown_host, unreachable),
            Verdict::OwnerUnproven
        );
        assert_eq!(
            classify_row(&marked, None, &unreachable).verdict,
            Verdict::OwnerUnproven
        );
        let v1 = row("fx", Some(format!("{MARKER_PREFIX}1")));
        assert_eq!(verdict_of(&v1, unreachable), Verdict::OwnerUnproven);
        let pending = row(&pending_database_name(1), None);
        assert_eq!(verdict_of(&pending, unreachable), Verdict::OwnerUnproven);
        for comment in [
            format!("{MARKER_PREFIX}1 extra"),
            format!("x {MARKER_PREFIX}1"),
            format!("{MARKER_PREFIX}1 host=a b pid=4 start=- lstart=-"),
            format!("{MARKER_PREFIX}1 host=h pid=0 start=- lstart=-"),
            format!("{MARKER_PREFIX}1 host=h pid=4294967295 start=- lstart=-"),
        ] {
            assert_eq!(
                verdict_of(&row("fx", Some(comment.clone())), unreachable),
                Verdict::Malformed,
                "{comment}"
            );
        }
        assert_eq!(
            verdict_of(&row("agentdesk_pending_1_notuuid", None), unreachable),
            Verdict::Malformed
        );
    }

    #[test]
    fn reclaim_protected_names_abort_sweep() {
        let gone = |_: &Owner| ProcessIdentityProbe::GoneOrReused;
        for name in PROTECTED_DATABASE_NAMES {
            let rows = [
                row("fx_dead", v2(0, &owner(HOST, 41))),
                row(name, v2(0, &owner(HOST, 41))),
            ];
            assert!(classify(&rows, Some(HOST), &gone).is_err(), "{name}");
        }
        let template = FixtureRow {
            is_template: true,
            ..row("fx_template", v2(0, &owner(HOST, 41)))
        };
        assert!(classify(&[template], Some(HOST), &gone).is_err());
    }

    #[test]
    fn reclaim_gate_decision() {
        let gate =
            |sysid: Option<u64>, operational: bool, opt_in: Option<&str>, deny: Option<&str>| {
                decide_gate(&GateInputs {
                    sysid,
                    operational_present: operational,
                    opt_in,
                    deny,
                })
            };
        let canonical = CANONICAL_SERVER_SYSIDS[0];
        let canonical_text = canonical.to_string();
        assert_eq!(gate(Some(42), false, Some("42"), None), Gate::Reclaim);
        assert_eq!(
            gate(Some(42), false, Some(" 42 "), Some("7,8")),
            Gate::Reclaim
        );
        let refused = [
            (
                gate(None, false, Some("42"), None),
                "ServerIdentityUnreadable",
            ),
            (
                gate(Some(canonical), false, Some(&canonical_text), None),
                "DeniedServer",
            ),
            (
                gate(Some(42), false, Some("42"), Some("7, 42")),
                "DeniedServer",
            ),
            (
                gate(Some(42), false, Some("42"), Some("7 42")),
                "DenyListMalformed",
            ),
            (
                gate(Some(42), false, Some("42"), Some("7,")),
                "DenyListMalformed",
            ),
            (
                gate(Some(42), true, Some("42"), None),
                "OperationalDatabasePresent",
            ),
            (gate(Some(42), false, None, None), "NotOptedIn"),
            (gate(Some(42), false, Some("42 43"), None), "OptInMalformed"),
            (gate(Some(42), false, Some("42,43"), None), "OptInMalformed"),
            (
                gate(Some(42), false, Some("123456789012345678901"), None),
                "OptInMalformed",
            ),
            (gate(Some(42), false, Some("43"), None), "OptInMismatch"),
        ];
        for (index, (decided, reason)) in refused.into_iter().enumerate() {
            assert_eq!(decided, Gate::ListOnly(reason), "case {index}");
        }
    }

    #[derive(Default)]
    struct MemoryOut(Vec<u8>);

    impl Write for MemoryOut {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl AuditFile for MemoryOut {
        fn lock(&self) -> std::io::Result<()> {
            Ok(())
        }
        fn unlock(&self) -> std::io::Result<()> {
            Ok(())
        }
        fn ends_mid_line(&mut self) -> std::io::Result<bool> {
            Ok(false)
        }
        fn sync_data(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeBackend {
        changed: std::collections::HashMap<String, Option<CurrentRow>>,
        dropped: Vec<String>,
    }

    impl ReclaimBackend for FakeBackend {
        async fn current(&mut self, name: &str) -> Result<Option<CurrentRow>, String> {
            if let Some(changed) = self.changed.remove(name) {
                return Ok(changed);
            }
            let planned = row(name, v2(0, &owner(HOST, 41)));
            Ok(Some(CurrentRow {
                oid: planned.oid,
                owner_role: planned.owner_role,
                comment: planned.comment,
                is_template: false,
                has_session: false,
            }))
        }
        async fn drop_database(&mut self, name: &str) -> Result<(), String> {
            self.dropped.push(name.to_string());
            Ok(())
        }
    }

    async fn run_execute(
        plan: &[Classified],
        backend: &mut FakeBackend,
        probe: impl Fn(&Owner) -> ProcessIdentityProbe,
    ) -> Outcome {
        let mut log = AuditLog {
            out: MemoryOut::default(),
        };
        let plan: Vec<&Classified> = plan.iter().collect();
        execute(
            &plan,
            1,
            &mut log,
            backend,
            Some(HOST),
            &probe,
            RECLAIM_DROP_BUDGET,
        )
        .await
    }

    #[tokio::test]
    async fn reclaim_execute_rechecks_before_drop() {
        let names = [
            "fx_gone",
            "fx_oid",
            "fx_comment",
            "fx_role",
            "fx_session",
            "fx_template",
            "fx_alive",
            "fx_ok",
        ];
        let plan: Vec<Classified> = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let pid = if *name == "fx_alive" { 99 } else { 41 };
                Classified {
                    row: row(name, v2(0, &owner(HOST, pid))),
                    created_at: Some(i64::try_from(index).unwrap_or_default()),
                    owner: Some(owner(HOST, pid)),
                    verdict: Verdict::OwnerDead,
                }
            })
            .collect();
        let base = |_: &str| CurrentRow {
            oid: 1,
            owner_role: 10,
            comment: v2(0, &owner(HOST, 41)),
            is_template: false,
            has_session: false,
        };
        let mut backend = FakeBackend::default();
        backend.changed.insert("fx_gone".into(), None);
        backend
            .changed
            .insert("fx_oid".into(), Some(CurrentRow { oid: 2, ..base("") }));
        backend.changed.insert(
            "fx_comment".into(),
            Some(CurrentRow {
                comment: v2(5, &owner(HOST, 41)),
                ..base("")
            }),
        );
        backend.changed.insert(
            "fx_role".into(),
            Some(CurrentRow {
                owner_role: 11,
                ..base("")
            }),
        );
        backend.changed.insert(
            "fx_session".into(),
            Some(CurrentRow {
                has_session: true,
                ..base("")
            }),
        );
        backend.changed.insert(
            "fx_template".into(),
            Some(CurrentRow {
                is_template: true,
                ..base("")
            }),
        );
        backend.changed.insert(
            "fx_alive".into(),
            Some(CurrentRow {
                comment: v2(0, &owner(HOST, 99)),
                ..base("")
            }),
        );
        let probe = |owner: &Owner| {
            if owner.pid == 99 {
                ProcessIdentityProbe::Same
            } else {
                ProcessIdentityProbe::GoneOrReused
            }
        };
        let outcome = run_execute(&plan, &mut backend, probe).await;
        assert_eq!(backend.dropped, ["fx_ok"]);
        assert_eq!(outcome.kept, names[..7].to_vec());
        assert_eq!(outcome.stopped, None);
    }

    #[tokio::test]
    #[ignore]
    async fn pg_reclaim_dry_run() {
        let base = crate::db::postgres::postgres_test_database_url_base()
            .expect("pg_reclaim_dry_run requires POSTGRES_TEST_DATABASE_URL_BASE");
        let admin = crate::db::postgres::connect_test_pool(&format!("{base}/postgres"), LABEL)
            .await
            .expect("connect admin pool");
        let (sysid, operational_present) = observe_server(&admin).await.expect("observe");
        let (opt_in, deny) = (env_value(OPT_IN_ENV), env_value(DENY_ENV));
        let gate = decide_gate(&GateInputs {
            sysid,
            operational_present,
            opt_in: opt_in.as_deref(),
            deny: deny.as_deref(),
        });
        let rows = list_fixture_rows(&admin).await.expect("list");
        let classified = match classify(&rows, local_host(), &probe_owner) {
            Ok(classified) => classified,
            Err(error) => panic!("sweep would abort: {error}"),
        };
        println!("{}; gate={gate:?}", summary(sysid, &classified));
        for entry in &classified {
            println!(
                "  {:?} {} oid={} created_at={:?} owner={:?}",
                entry.verdict, entry.row.name, entry.row.oid, entry.created_at, entry.owner
            );
        }
    }
}
