use super::{Check, CheckGroup, CheckTemplate, dcserver_log_hint};
use crate::cli::doctor::contract::SecurityExposure;
use crate::config;
use crate::domain::fix_safety::FixSafety;
use crate::services::onboarding::dependencies::{install_hint, postgres_program};
use serde_json::{Value, json};

pub(super) fn check_postgres_connection(cfg: &config::Config) -> Check {
    let tmpl = CheckTemplate::new("postgres_connection", CheckGroup::Core, "PostgreSQL");
    let summary = crate::services::settings::startup::database_summary(cfg);
    let required = postgres_program(false);
    let disabled = tmpl
        .warn("disabled", required.manual)
        .with_expected_actual("postgres bootstrap configured", "disabled")
        .with_next_steps(vec![install_hint(required.install).into()]);
    if !crate::services::settings::startup::database_enabled(cfg) {
        return disabled;
    }

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return tmpl
                .fail(
                    format!("{summary} — runtime init failed"),
                    "postgres 연결 검증용 async runtime 생성에 실패했습니다.",
                )
                .with_expected_actual(
                    "postgres check runtime initializes",
                    format!("runtime build failed: {error}"),
                );
        }
    };

    match runtime.block_on(crate::services::settings::startup::connect(cfg)) {
        Ok(Some(pool)) => {
            let migration_status = runtime.block_on(crate::db::postgres::migration_status(&pool));
            let checksum_mismatches = runtime
                .block_on(crate::db::postgres::applied_migration_checksum_mismatch_details(&pool));
            drop(pool);
            let pg = tmpl.with_subsystem("postgres");
            let pg_fail = pg
                .clone()
                .with_fix_safety(FixSafety::NotFixable)
                .with_security_exposure(SecurityExposure::OperationalMetadata);
            match (migration_status, checksum_mismatches) {
                (Ok(status), Ok(checksum_mismatches)) => {
                    let unsuccessful: Vec<_> = status.applied.iter()
                        .filter(|migration| !migration.success)
                        .map(|migration| migration.version)
                        .collect();
                    let mut evidence = json!({
                        "applied_count": status.applied.len(),
                        "resolved_count": status.resolved_versions.len(),
                    });
                    let check = if status.missing_from_resolved.is_empty()
                        && unsuccessful.is_empty()
                        && checksum_mismatches.is_empty()
                    {
                        pg.ok(format!(
                            "{summary} — ok; applied={} resolved={} pending={}",
                            status.applied.len(),
                            status.resolved_versions.len(),
                            status.pending_versions.len(),
                        ))
                        .with_expected_actual("postgres connection and migration metadata readable", "ok")
                    } else {
                        evidence["missing_from_resolved"] = json!(status.missing_from_resolved);
                        evidence["unsuccessful_versions"] = json!(unsuccessful);
                        pg_fail.fail(
                            format!(
                                "{summary} — migration drift: missing_from_resolved={:?} unsuccessful={unsuccessful:?} checksum_mismatches={}",
                                status.missing_from_resolved,
                                format_checksum_mismatches(&checksum_mismatches)
                            ),
                            "Postgres _sqlx_migrations contains drift or unsuccessful migration records.",
                        )
                        .with_expected_actual(
                            "applied migrations all exist in resolved migrations, succeeded, and checksum-matched",
                            "migration drift, checksum mismatch, or unsuccessful migration",
                        )
                    };
                    evidence["pending_versions"] = json!(status.pending_versions);
                    evidence["checksum_mismatches"] = Value::Array(checksum_mismatch_evidence(&checksum_mismatches));
                    check.with_evidence(evidence)
                }
                (Err(error), _) => pg_fail
                    .fail(
                        format!("{summary} — migration metadata failed"),
                        "Postgres connection succeeded but read-only migration metadata could not be queried.",
                    )
                    .with_expected_actual("read-only _sqlx_migrations query succeeds", error),
                (_, Err(error)) => pg_fail
                    .fail(
                        format!("{summary} — migration checksum verification failed"),
                        "Postgres connection succeeded but read-only migration checksum metadata could not be queried.",
                    )
                    .with_expected_actual("read-only _sqlx_migrations checksum query succeeds", error),
            }
        }
        Ok(None) => disabled,
        Err(error) => tmpl
            .fail(
                format!("{summary} — failed"),
                "check the DATABASE_URL or database configuration values (host/port/dbname/user/password).",
            )
            .with_expected_actual("postgres connection succeeds", error)
            .with_next_steps(vec![
                "agentdesk doctor --json".to_string(),
                format!("tail -n 200 {}", dcserver_log_hint()),
            ]),
    }
}

pub(super) fn checksum_mismatch_evidence(
    mismatches: &[crate::db::postgres::MigrationChecksumMismatch],
) -> Vec<Value> {
    mismatches
        .iter()
        .map(|mismatch| {
            json!({
                "version": mismatch.version,
                "applied_checksum": mismatch.applied_checksum,
                "resolved_checksum": mismatch.resolved_checksum,
            })
        })
        .collect()
}

pub(super) fn format_checksum_mismatches(
    mismatches: &[crate::db::postgres::MigrationChecksumMismatch],
) -> String {
    let parts = mismatches
        .iter()
        .map(|mismatch| {
            format!(
                "version={} applied_checksum={} resolved_checksum={}",
                mismatch.version, mismatch.applied_checksum, mismatch.resolved_checksum
            )
        })
        .collect::<Vec<_>>();
    format!("[{}]", parts.join(", "))
}
