use crate::services::provider::runtime::{ProviderRuntimeExt, ProviderRuntimeProbe};
#[cfg(target_os = "macos")]
mod fd_headroom;
#[cfg(target_os = "macos")]
mod fd_usage;

mod health_snapshot;
use health_snapshot::fetch_health_snapshot;
mod provider_bindings;
use provider_bindings::build_provider_checks;
mod runtime_checks;
mod service_manager;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::contract::{DoctorProfile, SecurityExposure, Severity};
use super::{health, mailbox};
use crate::domain::fix_safety::FixSafety;
use crate::services::discord::startup_doctor::RunContext;

mod api_exposure;
mod config_dir_checks;
mod db_checks;
mod discord_checks;
mod disk_usage;
use disk_usage::check_disk_usage;
mod configuration_audit;
mod optional_connector_checks;
use crate::cli::dcserver;
use crate::config;
use crate::domain::provider::ProviderKind;
use optional_connector_checks::build_optional_connector_checks;
use serde::Serialize;
use serde_json::{Value, json};
#[derive(Clone, Debug)]
pub(crate) struct DoctorOptions {
    pub(crate) fix: bool,
    pub(crate) json: bool,
    pub(crate) allow_restart: bool,
    pub(crate) allow_remote: bool,
    pub(crate) profile: Option<DoctorProfile>,
    pub(crate) run_context: RunContext,
    pub(crate) artifact_path: Option<PathBuf>,
}

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum CheckGroup {
        Core => "core",
        ProviderRuntime => "provider_runtime",
        OptionalConnectors => "optional_connectors",
    }
    fn as_str(self) -> &'static str
);

impl CheckGroup {
    fn default_subsystem(self) -> &'static str {
        match self {
            CheckGroup::Core => "server",
            CheckGroup::ProviderRuntime => "provider_runtime",
            CheckGroup::OptionalConnectors => "optional_connectors",
        }
    }
}

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum CheckStatus {
        Pass => "pass",
        Warn => "warn",
        Fail => "fail",
    }
    fn as_str(self) -> &'static str
);

#[derive(Clone)]
struct Check {
    id: &'static str,
    group: CheckGroup,
    name: &'static str,
    status: CheckStatus,
    severity: Severity,
    subsystem: &'static str,
    detail: String,
    guidance: Option<String>,
    path: Option<String>,
    expected: Option<String>,
    actual: Option<String>,
    next_steps: Vec<String>,
    evidence: Option<Value>,
    fix_safety: FixSafety,
    security_exposure: SecurityExposure,
}

impl Serialize for Check {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut out = serializer.serialize_struct("Check", 16)?;
        out.serialize_field("id", self.id)?;
        out.serialize_field("group", self.group.as_str())?;
        out.serialize_field("name", self.name)?;
        out.serialize_field("status", self.status.as_str())?;
        out.serialize_field("severity", &self.severity)?;
        out.serialize_field("subsystem", self.subsystem)?;
        out.serialize_field("ok", &matches!(self.status, CheckStatus::Pass))?;
        out.serialize_field("detail", &self.detail)?;
        out.serialize_field("guidance", &self.guidance)?;
        out.serialize_field("path", &self.path)?;
        out.serialize_field("expected", &self.expected)?;
        out.serialize_field("actual", &self.actual)?;
        out.serialize_field("next_steps", &self.next_steps)?;
        out.serialize_field("evidence", &self.evidence)?;
        out.serialize_field("fix_safety", &self.fix_safety)?;
        out.serialize_field("security_exposure", &self.security_exposure)?;
        out.end()
    }
}

impl Check {
    fn new(
        id: &'static str,
        group: CheckGroup,
        name: &'static str,
        status: CheckStatus,
        detail: impl Into<String>,
        guidance: Option<String>,
    ) -> Self {
        let (severity, fix_safety) = match status {
            CheckStatus::Pass => (Severity::Info, FixSafety::ReadOnly),
            CheckStatus::Warn => (Severity::Warning, FixSafety::ReadOnly),
            CheckStatus::Fail => (Severity::Error, FixSafety::NotFixable),
        };
        Self {
            id,
            group,
            name,
            status,
            severity,
            subsystem: group.default_subsystem(),
            detail: detail.into(),
            guidance,
            path: None,
            expected: None,
            actual: None,
            next_steps: Vec::new(),
            evidence: None,
            fix_safety,
            security_exposure: SecurityExposure::None,
        }
    }

    fn ok(
        id: &'static str,
        group: CheckGroup,
        name: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self::new(id, group, name, CheckStatus::Pass, detail, None)
    }

    fn warn(
        id: &'static str,
        group: CheckGroup,
        name: &'static str,
        detail: impl Into<String>,
        guidance: impl Into<String>,
    ) -> Self {
        Self::new(
            id,
            group,
            name,
            CheckStatus::Warn,
            detail,
            Some(guidance.into()),
        )
    }

    fn fail(
        id: &'static str,
        group: CheckGroup,
        name: &'static str,
        detail: impl Into<String>,
        guidance: impl Into<String>,
    ) -> Self {
        Self::new(
            id,
            group,
            name,
            CheckStatus::Fail,
            detail,
            Some(guidance.into()),
        )
    }

    fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    fn with_expected_actual(
        mut self,
        expected: impl Into<String>,
        actual: impl Into<String>,
    ) -> Self {
        self.expected = Some(expected.into());
        self.actual = Some(actual.into());
        self
    }

    fn with_next_steps(mut self, next_steps: Vec<String>) -> Self {
        self.next_steps = next_steps;
        self
    }

    fn with_severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }

    fn with_subsystem(mut self, subsystem: &'static str) -> Self {
        self.subsystem = subsystem;
        self
    }

    fn with_evidence(mut self, evidence: Value) -> Self {
        self.evidence = Some(evidence);
        self
    }

    fn with_fix_safety(mut self, fix_safety: FixSafety) -> Self {
        self.fix_safety = fix_safety;
        self
    }

    fn with_security_exposure(mut self, security_exposure: SecurityExposure) -> Self {
        self.security_exposure = security_exposure;
        self
    }
}

#[derive(Clone)]
struct CheckTemplate {
    id: &'static str,
    group: CheckGroup,
    name: &'static str,
    subsystem: Option<&'static str>,
    path: Option<String>,
    fix_safety: Option<FixSafety>,
    security_exposure: Option<SecurityExposure>,
    evidence: Option<Value>,
}

impl CheckTemplate {
    fn new(id: &'static str, group: CheckGroup, name: &'static str) -> Self {
        Self {
            id,
            group,
            name,
            subsystem: None,
            path: None,
            fix_safety: None,
            security_exposure: None,
            evidence: None,
        }
    }

    fn with_subsystem(mut self, subsystem: &'static str) -> Self {
        self.subsystem = Some(subsystem);
        self
    }

    fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    fn with_fix_safety(mut self, fix_safety: FixSafety) -> Self {
        self.fix_safety = Some(fix_safety);
        self
    }

    fn with_security_exposure(mut self, security_exposure: SecurityExposure) -> Self {
        self.security_exposure = Some(security_exposure);
        self
    }

    fn with_evidence(mut self, evidence: Value) -> Self {
        self.evidence = Some(evidence);
        self
    }

    fn apply(&self, mut check: Check) -> Check {
        if let Some(subsystem) = self.subsystem {
            check = check.with_subsystem(subsystem);
        }
        if let Some(path) = &self.path {
            check = check.with_path(path.clone());
        }
        if let Some(fix_safety) = self.fix_safety {
            check = check.with_fix_safety(fix_safety);
        }
        if let Some(security_exposure) = self.security_exposure {
            check = check.with_security_exposure(security_exposure);
        }
        if let Some(evidence) = &self.evidence {
            check = check.with_evidence(evidence.clone());
        }
        check
    }

    fn ok(&self, detail: impl Into<String>) -> Check {
        self.apply(Check::ok(self.id, self.group, self.name, detail))
    }

    fn warn(&self, detail: impl Into<String>, guidance: impl Into<String>) -> Check {
        self.apply(Check::warn(
            self.id, self.group, self.name, detail, guidance,
        ))
    }

    fn fail(&self, detail: impl Into<String>, guidance: impl Into<String>) -> Check {
        self.apply(Check::fail(
            self.id, self.group, self.name, detail, guidance,
        ))
    }
}

#[derive(Clone, Serialize)]
struct FixAction {
    id: &'static str,
    name: &'static str,
    status: &'static str,
    ok: bool,
    detail: String,
    skipped: bool,
    requires_explicit_consent: bool,
    fix_safety: FixSafety,
    safety_gate: &'static str,
    skipped_reason: Option<String>,
    evidence: Option<Value>,
}

impl FixAction {
    fn new(
        id: &'static str,
        name: &'static str,
        status: &'static str,
        ok: bool,
        detail: impl Into<String>,
        fix_safety: FixSafety,
        safety_gate: &'static str,
    ) -> Self {
        Self {
            id,
            name,
            status,
            ok,
            detail: detail.into(),
            skipped: false,
            requires_explicit_consent: false,
            fix_safety,
            safety_gate,
            skipped_reason: None,
            evidence: None,
        }
    }

    fn ok(id: &'static str, name: &'static str, detail: impl Into<String>) -> Self {
        Self::new(
            id,
            name,
            "applied",
            true,
            detail,
            FixSafety::SafeLocalRepair,
            "safe_local_repair",
        )
    }

    fn fail(id: &'static str, name: &'static str, detail: impl Into<String>) -> Self {
        Self::new(
            id,
            name,
            "failed",
            false,
            detail,
            FixSafety::NotFixable,
            "repair_failed",
        )
    }

    fn skipped(
        id: &'static str,
        name: &'static str,
        detail: impl Into<String>,
        fix_safety: FixSafety,
        reason: impl Into<String>,
    ) -> Self {
        let mut action = Self::new(
            id,
            name,
            "skipped",
            true,
            detail,
            fix_safety,
            "explicit_consent_required",
        );
        action.skipped = true;
        action.requires_explicit_consent = !matches!(fix_safety, FixSafety::ReadOnly);
        action.skipped_reason = Some(reason.into());
        action
    }

    fn partial(id: &'static str, name: &'static str, detail: impl Into<String>) -> Self {
        let mut action = Self::new(
            id,
            name,
            "partial_repair",
            false,
            detail,
            FixSafety::ExplicitRestartRequired,
            "partial_repair_requires_operator",
        );
        action.requires_explicit_consent = true;
        action
    }

    fn with_safety_gate(mut self, safety_gate: &'static str) -> Self {
        self.safety_gate = safety_gate;
        self
    }

    fn with_evidence(mut self, evidence: Value) -> Self {
        self.evidence = Some(evidence);
        self
    }
}

#[derive(Serialize)]
pub(crate) struct DoctorSummary {
    passed: usize,
    warned: usize,
    failed: usize,
    total: usize,
}

#[derive(Serialize)]
pub(crate) struct DoctorSectionReport {
    status: &'static str,
    summary: DoctorSummary,
    check_ids: Vec<&'static str>,
}

#[derive(Serialize)]
pub(crate) struct DoctorReport {
    version: &'static str,
    ok: bool,
    fix_requested: bool,
    fix_applied: bool,
    run_context: &'static str,
    artifact_path: Option<String>,
    profile: Option<&'static str>,
    summary: DoctorSummary,
    sections: BTreeMap<&'static str, DoctorSectionReport>,
    checks: Vec<Check>,
    auto_fixes: Vec<FixAction>,
    fixes: Vec<FixAction>,
}

#[derive(Clone, Debug)]
struct HealthSnapshot {
    base: String,
    body: Option<Value>,
    error: Option<String>,
    failure: Option<HealthFailure>,
}

#[derive(Clone, Copy, Debug)]
enum HealthFailure {
    RemoteBlocked,
    Status(u16),
}

fn dcserver_log_hint() -> String {
    dcserver::dcserver_stdout_log_path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "~/.adk/release/logs/dcserver.stdout.log".to_string())
}

fn health_endpoint(base: &str) -> String {
    format!("{}/api/health", base.trim_end_matches('/'))
}

fn health_detail_endpoint(base: &str) -> String {
    format!("{}/api/health/detail", base.trim_end_matches('/'))
}

fn highest_reason_severity(reasons: &[health::ClassifiedReason]) -> Severity {
    [Severity::Critical, Severity::Error, Severity::Warning]
        .into_iter()
        .find(|level| reasons.iter().any(|reason| reason.severity == *level))
        .unwrap_or(Severity::Info)
}

fn highest_reason_fix_safety(reasons: &[health::ClassifiedReason]) -> FixSafety {
    reasons
        .iter()
        .map(|reason| reason.fix_safety)
        .max_by_key(|safety| safety.restriction_rank())
        .unwrap_or(FixSafety::ReadOnly)
}

mod core_checks;
use core_checks::build_core_checks;

fn core_engine_checks(cfg: &config::Config) -> Vec<Check> {
    use crate::services::session_host::registry::{CoreEngineUsability, EngineInstall};
    let cores = config::session_hosts::BootSessionHosts::from_config(cfg)
        .map(|hosts| hosts.local_cores())
        .unwrap_or_default();
    crate::services::session_host::registry::onboarding_engines(&cores)
        .into_iter()
        .map(|found| {
            let engine = found.engine;
            let local = cores.iter().find(|core| core.host.label() == engine);
            let check = CheckTemplate::new(engine, CheckGroup::ProviderRuntime, engine);
            match found.usability {
                CoreEngineUsability::Absent if local.is_some() => check.fail(
                    "not installed",
                    match found.install {
                        EngineInstall::Run(command) => command.to_owned(),
                        EngineInstall::Open(page) => format!("open {page}"),
                    },
                ),
                CoreEngineUsability::Absent => check.ok("not installed"),
                CoreEngineUsability::Usable => check.ok("usable"),
                CoreEngineUsability::Unanswered(error) => check.warn(
                    format!("installed but not responding: {error}"),
                    local.map_or(found.list, |_| "agentdesk doctor".into()),
                ),
            }
        })
        .collect()
}

type CheckStage<T> = (&'static str, fn(&T) -> Vec<Check>);

fn run_stages<T: Sync, const N: usize>(
    options: &DoctorOptions,
    interactive: bool,
    emit: impl Fn(&str),
    prepare: impl FnOnce() -> T,
    stages: [CheckStage<T>; N],
) -> Vec<Check> {
    let announce = |target: &str| {
        if interactive && !options.json {
            emit(target);
        }
    };
    if options.fix {
        announce("safe fixes");
    }
    announce("server health");
    let context = &prepare();
    std::thread::scope(|scope| {
        let running = stages.map(|(target, run)| {
            announce(target);
            scope.spawn(move || run(context))
        });
        running
            .into_iter()
            .flat_map(|s| s.join().expect("checks"))
            .collect()
    })
}

fn print_group(title: &str, group: CheckGroup, checks: &[Check]) {
    let mut group_checks = checks
        .iter()
        .filter(|check| check.group == group)
        .peekable();
    if group_checks.peek().is_none() {
        return;
    }
    println!("{title}");
    for check in group_checks {
        let status = match check.status {
            CheckStatus::Pass => "✓ [PASS]",
            CheckStatus::Warn => "! [WARN]",
            CheckStatus::Fail => "✗ [FAIL]",
        };
        println!("  {status} {}: {}", check.name, check.detail);
        if let Some(guidance) = check.guidance.as_deref().filter(|s| !s.trim().is_empty()) {
            println!("      → {guidance}");
        }
        if !check.next_steps.is_empty() {
            println!("      → try: {}", check.next_steps.join(" or "));
        }
    }
    println!();
}

fn snapshot_is_healthy(snapshot: &HealthSnapshot) -> bool {
    let Some(body) = snapshot.body.as_ref() else {
        return false;
    };

    if let Some(status) = body.get("status").and_then(Value::as_str) {
        return status == "healthy";
    }

    let ok = body.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let db = body.get("db").and_then(Value::as_bool).unwrap_or(false);
    ok && db
}

fn apply_service_fix(snapshot: &HealthSnapshot, options: &DoctorOptions) -> Vec<FixAction> {
    const READY_TIMEOUT: Duration = Duration::from_secs(30);

    if snapshot_is_healthy(snapshot) {
        return Vec::new();
    }

    if !options.allow_restart {
        return vec![FixAction::skipped(
            "service_restart",
            "Service Restart",
            "skipped dcserver service restart",
            FixSafety::ExplicitRestartRequired,
            "rerun with --fix --allow-restart to permit service restart",
        )];
    }

    #[cfg(target_os = "macos")]
    {
        let label = dcserver::current_dcserver_launchd_label();
        if dcserver::is_launchd_job_loaded(&label) {
            return vec![
                match dcserver::restart_launchd_dcserver_and_verify(&label, READY_TIMEOUT) {
                    Ok(()) => FixAction::ok(
                        "service_restart",
                        "Service Restart",
                        format!("launchd kickstart succeeded for {label}"),
                    ),
                    Err(e) => FixAction::fail(
                        "service_restart",
                        "Service Restart",
                        format!("launchd kickstart failed for {label}: {e}"),
                    ),
                },
            ];
        }
        return Vec::new();
    }

    #[cfg(target_os = "linux")]
    {
        if dcserver::is_systemd_service_enabled() || dcserver::is_systemd_service_active() {
            return vec![
                match dcserver::restart_systemd_dcserver_and_verify(READY_TIMEOUT) {
                    Ok(()) => FixAction::ok(
                        "service_restart",
                        "Service Restart",
                        "systemd --user restart succeeded for agentdesk-dcserver",
                    ),
                    Err(e) => FixAction::fail(
                        "service_restart",
                        "Service Restart",
                        format!("systemd --user restart failed: {e}"),
                    ),
                },
            ];
        }
        return Vec::new();
    }

    #[cfg(target_os = "windows")]
    {
        if dcserver::is_windows_service_installed() {
            return vec![
                match dcserver::restart_windows_dcserver_and_verify(READY_TIMEOUT) {
                    Ok(()) => FixAction::ok(
                        "service_restart",
                        "Service Restart",
                        "Windows service restart succeeded for AgentDeskDcserver",
                    ),
                    Err(e) => FixAction::fail(
                        "service_restart",
                        "Service Restart",
                        format!("Windows service restart failed: {e}"),
                    ),
                },
            ];
        }
        return Vec::new();
    }

    #[allow(unreachable_code)]
    Vec::new()
}

mod fix_apply;
mod observation_checks;
mod repair_response;
mod report_assembly;
use observation_checks::check_mailbox_consistency;
#[cfg(test)]
mod observation_tests;
mod stale_mailbox_repair;

fn apply_stale_mailbox_fixes(snapshot: &HealthSnapshot, options: &DoctorOptions) -> Vec<FixAction> {
    stale_mailbox_repair::apply_stale_mailbox_fixes_with_post(
        snapshot,
        options,
        crate::cli::client::post_json_value,
    )
}

fn print_fix_actions(actions: &[FixAction]) {
    if actions.is_empty() {
        return;
    }

    println!("Applying safe fixes");
    for action in actions {
        let status = match (action.skipped, action.ok) {
            (true, _) => "! [SKIPPED]",
            (_, true) => "✓ [APPLIED]",
            _ => "✗ [FAILED]",
        };
        println!("  {status} {}: {}", action.name, action.detail);
        if let Some(reason) = &action.skipped_reason {
            println!("      → {}", reason);
        }
    }
    println!();
}

pub(crate) fn run_doctor_report(options: DoctorOptions) -> Result<DoctorReport, String> {
    config::test_instance::environment::refuse_service_management()?;
    let mut actions = Vec::new();
    let mut checks = run_stages::<(config::Config, HealthSnapshot, Option<Check>), _>(
        &options,
        std::io::stderr().is_terminal(),
        |target| eprintln!("Checking {target}..."),
        || {
            let current_audit =
                (options.run_context == RunContext::ManualCli).then(core_checks::check_config_file);
            let cfg = config::runtime_config();
            if options.fix
                && current_audit
                    .as_ref()
                    .is_none_or(|check| check.status != CheckStatus::Fail)
            {
                actions = fix_apply::apply_safe_fixes(&cfg);
                let before = fetch_health_snapshot(&options);
                actions.extend(apply_service_fix(&before, &options));
                actions.extend(apply_stale_mailbox_fixes(&before, &options));
            }
            (cfg, fetch_health_snapshot(&options), current_audit)
        },
        [
            (
                "server, configuration, disk usage",
                |(cfg, snapshot, audit)| build_core_checks(cfg, snapshot, audit.clone()),
            ),
            ("providers", |(cfg, health, _)| {
                build_provider_checks(cfg, health)
            }),
            ("session engines", |(cfg, ..)| core_engine_checks(cfg)),
            ("connectors", |_| build_optional_connector_checks()),
        ],
    );
    if let Some(profile) = options.profile {
        checks.retain(|check| doctor_profile_includes_check(profile, check));
    }
    Ok(report_assembly::build_report(&options, &checks, &actions))
}

fn doctor_profile_includes_check(profile: DoctorProfile, check: &Check) -> bool {
    match profile {
        DoctorProfile::Quick => {
            check.id == "config_audit"
                || matches!(
                    check.subsystem,
                    "server" | "health" | "provider_runtime" | "optional_connectors"
                )
        }
        DoctorProfile::Deep => true,
        DoctorProfile::Security => {
            matches!(
                check.subsystem,
                "security" | "config_audit" | "health" | "provider_runtime"
            ) || !matches!(check.security_exposure, SecurityExposure::None)
        }
    }
}

pub fn cmd_doctor(options: DoctorOptions) -> Result<(), String> {
    let json_output = options.json;
    if !json_output {
        println!("AgentDesk Doctor v{}\n", env!("CARGO_PKG_VERSION"));
    }

    let report = run_doctor_report(options)?;
    let summary = &report.summary;
    if json_output {
        let json = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("failed to serialize doctor report: {e}"))?;
        println!("{json}");
    } else {
        if report.fix_requested {
            print_fix_actions(&report.fixes);
        }
        for (group, label) in [
            (CheckGroup::Core, "Core"),
            (CheckGroup::ProviderRuntime, "Provider Runtime"),
            (CheckGroup::OptionalConnectors, "Optional Connectors"),
        ] {
            print_group(label, group, &report.checks);
        }

        println!(
            "  {} passed, {} warned, {} failed out of {} checks",
            summary.passed, summary.warned, summary.failed, summary.total
        );
    }

    let failed = summary.failed;
    if failed > 0 {
        Err(format!("{failed} diagnostic check(s) failed"))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod profile_filter_tests {
    use super::db_checks::{checksum_mismatch_evidence, format_checksum_mismatches};
    use super::report_assembly::build_report;
    use super::{
        Check, CheckGroup, DoctorOptions, DoctorProfile, HealthSnapshot, RunContext,
        check_mailbox_consistency, doctor_profile_includes_check,
    };
    use serde_json::json;

    #[test]
    fn doctor_uses_shared_program_readiness() {
        use crate::services::onboarding::dependencies::{ProgramState, program};
        for (state, label) in [
            (ProgramState::Ready, "ready"),
            (ProgramState::Missing, "missing"),
            (ProgramState::LoginRequired, "login_required"),
        ] {
            let mut row = program("gh").unwrap();
            row.state = state;
            let check = super::optional_connector_checks::program_check(row);
            assert_eq!(check.evidence.unwrap()["state"], label);
            assert_eq!(
                check.status == super::CheckStatus::Pass,
                state == ProgramState::Ready
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn doctor_engine_checks_use_the_registry_list_result() {
        use crate::services::session_host::registry::use_core_binary_for_test;
        use std::os::unix::fs::PermissionsExt;

        let root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let config = crate::config::Config::default();
        let initial = super::core_engine_checks(&config);
        assert_eq!(initial.len(), 2);
        assert!(initial.iter().all(|check| check.detail == "not installed"));
        assert!(
            initial
                .iter()
                .all(|check| check.status == super::CheckStatus::Pass)
        );
        let _hc = root.set_value("HC_SOCKET", "/tmp/test-core.sock");
        let _rex = root.set_value("REX_SERVER", "ssh://fixture.invalid");
        let _secret = root.set_value("ENGINE_FIXTURE_TOKEN", "fixture-only-value");
        for (name, body) in [
            (
                "hc",
                "test \"$*\" = ls && test \"$HC_SOCKET\" = /tmp/test-core.sock && test -z \"$ENGINE_FIXTURE_TOKEN\"",
            ),
            (
                "rex",
                "test \"$*\" = '--autostart=false ls' && test -z \"$REX_SERVER\" && test -z \"$ENGINE_FIXTURE_TOKEN\" || exit 4; printf 'test server refused\\n' >&2; exit 3",
            ),
        ] {
            let path = root.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            use_core_binary_for_test(path.clone(), path);
        }
        let checks = super::core_engine_checks(&config);
        let hc = checks.iter().find(|check| check.id == "hc").unwrap();
        let rex = checks.iter().find(|check| check.id == "rex").unwrap();
        assert_eq!(hc.status, super::CheckStatus::Pass);
        assert_eq!(hc.detail, "usable");
        assert_eq!(rex.status, super::CheckStatus::Warn);
        assert_eq!(
            rex.detail,
            "installed but not responding: test server refused\n"
        );
        assert!(!rex.guidance.as_deref().unwrap().contains("install"));
        assert!(
            rex.guidance
                .as_deref()
                .unwrap()
                .contains("rex --autostart=false ls")
        );
    }

    #[cfg(unix)]
    #[test]
    fn doctor_fails_only_for_the_missing_local_engine() {
        use super::CheckStatus::{Fail, Pass};
        use crate::config::session_hosts::CoreConfig;

        let root = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::Config::default();
        let hosts = &mut cfg.session_hosts;
        for (section, node) in [(&mut hosts.herdr_core, "one"), (&mut hosts.rex, "two")] {
            section.endpoints.insert(
                node.into(),
                CoreConfig {
                    execution_node: node.into(),
                    socket_path: root.path().join(node),
                },
            );
        }
        hosts.herdr_core.default_endpoint = Some("one".into());
        for (node, hc, rex) in [("one", Fail, Pass), ("two", Pass, Fail)] {
            cfg.cluster.instance_id = Some(node.into());
            let checks = super::core_engine_checks(&cfg);
            for (engine, expected) in [("hc", hc), ("rex", rex)] {
                let check = checks.iter().find(|check| check.id == engine).unwrap();
                assert_eq!(check.status, expected, "{engine} on {node}");
                if expected == Fail {
                    let fix = check.guidance.as_deref().unwrap();
                    assert!(fix.contains("curl -fsSL") || fix.contains("open https://"));
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn doctor_asks_the_server_that_sessions_use() {
        use crate::config::session_hosts::CoreConfig;
        use crate::services::session_host::registry::use_core_binary_for_test;
        use std::os::unix::fs::PermissionsExt;

        let root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let _hc = root.set_value("HC_SOCKET", "/tmp/ambient-core.sock");
        let _rex = root.set_value("REX_SERVER", "unix:///tmp/ambient-rex.sock");
        let _state = root.set_value("XDG_STATE_HOME", "/tmp/engine-state");
        for (name, server) in [
            ("hc", "$HC_SOCKET $XDG_STATE_HOME $*"),
            ("rex", "$REX_SERVER $*"),
        ] {
            let path = root.path().join(name);
            let body = format!("#!/bin/sh\nprintf '%s' \"{server}\" >&2\nexit 1\n");
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            use_core_binary_for_test(path.clone(), path);
        }
        let unconfigured = crate::config::Config::default();
        let mut configured = unconfigured.clone();
        configured.cluster.instance_id = Some("here".into());
        let hosts = &mut configured.session_hosts;
        for (section, socket) in [
            (&mut hosts.herdr_core, "/tmp/configured-core.sock"),
            (&mut hosts.rex, "/tmp/configured-rex.sock"),
        ] {
            let core = CoreConfig {
                execution_node: "here".into(),
                socket_path: socket.into(),
            };
            section.endpoints.insert("local".into(), core);
        }
        let asked = [&unconfigured, &configured].map(|config| {
            let checks = super::core_engine_checks(config).into_iter();
            checks.map(|check| check.detail).collect::<Vec<_>>()
        });
        let answer = |asked: &str| format!("installed but not responding: {asked}");
        assert_eq!(
            asked,
            [
                [
                    answer("/tmp/ambient-core.sock /tmp/engine-state ls"),
                    answer("unix:///tmp/ambient-rex.sock --autostart=false ls"),
                ],
                [
                    answer("/tmp/configured-core.sock /tmp/engine-state ls"),
                    answer(
                        "unix:///tmp/ambient-rex.sock -S unix:///tmp/configured-rex.sock --autostart=false ls"
                    ),
                ],
            ]
        );
    }

    #[test]
    fn interactive_doctor_names_each_stage_before_its_checks_finish() {
        for (fix, json, interactive) in [
            (false, false, true),
            (true, false, true),
            (false, true, true),
            (false, false, false),
        ] {
            let options = DoctorOptions {
                fix,
                json,
                allow_restart: false,
                allow_remote: false,
                profile: None,
                run_context: RunContext::ManualCli,
                artifact_path: None,
            };
            let output = std::sync::Mutex::new(String::new());
            let visible = interactive && !json;
            let checks = super::run_stages(
                &options,
                interactive,
                |target| *output.lock().unwrap() += &format!("{target};"),
                || {
                    let seen = output.lock().unwrap();
                    assert_eq!(seen.contains("server health"), visible);
                    assert_eq!(seen.contains("fixes"), visible && fix);
                    &output
                },
                [
                    ("slow", |log: &&std::sync::Mutex<String>| {
                        vec![Check::ok(
                            "slow",
                            CheckGroup::Core,
                            "slow",
                            log.lock().unwrap().clone(),
                        )]
                    }),
                    ("next", |_| {
                        vec![Check::ok("next", CheckGroup::Core, "next", "")]
                    }),
                ],
            );
            assert_eq!(
                checks.iter().map(|c| c.id).collect::<Vec<_>>(),
                ["slow", "next"]
            );
            assert_eq!(checks[0].detail.contains("slow"), visible);
            assert_eq!(output.lock().unwrap().is_empty(), !visible);
        }
    }

    #[cfg(not(unix))]
    #[test]
    fn doctor_omits_engines_that_cannot_host_on_this_os() {
        assert!(super::core_engine_checks(&crate::config::Config::default()).is_empty());
    }

    #[test]
    fn mailbox_consistency_findings_use_provider_runtime_group() {
        let snapshot = HealthSnapshot {
            base: "http://localhost:8787".to_string(),
            body: Some(json!({
                "global_active": 0,
                "mailboxes": [{
                    "channel_id": 42,
                    "has_cancel_token": true,
                    "queue_depth": 0,
                    "watcher_attached": false,
                    "tmux_present": false,
                    "process_present": false
                }]
            })),
            error: None,
            failure: None,
        };

        let checks = check_mailbox_consistency(&snapshot);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].id, "mailbox_busy_without_active_turn");
        assert_eq!(checks[0].fix_safety, super::FixSafety::SafeLocalRepair);
        assert_eq!(checks[0].group, CheckGroup::ProviderRuntime);
        assert_eq!(checks[0].subsystem, "provider_runtime");
    }

    #[test]
    fn quick_profile_keeps_portable_optional_state_checks() {
        let audit = Check::ok("config_paths", CheckGroup::Core, "Config Paths", "ok")
            .with_subsystem("config_audit");
        let optional = Check::ok(
            "optional_obsidian_agents",
            CheckGroup::OptionalConnectors,
            "Obsidian agent prompts",
            "state=missing_config reason=missing_config",
        );
        for (check, included) in [(audit, false), (optional, true)] {
            assert_eq!(
                doctor_profile_includes_check(DoctorProfile::Quick, &check),
                included,
                "{}",
                check.id
            );
        }
    }

    #[test]
    fn json_report_exposes_portable_readiness_sections() {
        let checks = vec![
            Check::ok("runtime_root", CheckGroup::Core, "Runtime root", "ok")
                .with_subsystem("config"),
            Check::ok(
                "launchd_service",
                CheckGroup::Core,
                "Launchd service",
                "launchd not loaded in manual mode",
            )
            .with_subsystem("launchd"),
            Check::ok(
                "optional_obsidian_agents",
                CheckGroup::OptionalConnectors,
                "Obsidian agent prompts",
                "state=missing_config reason=missing_config",
            ),
        ];
        let options = DoctorOptions {
            fix: false,
            json: true,
            allow_restart: false,
            allow_remote: false,
            profile: None,
            run_context: RunContext::ManualCli,
            artifact_path: None,
        };
        let report = build_report(&options, &checks, &[]);

        for section in ["core", "config", "launchd", "optional_connectors"] {
            assert!(
                report.sections.contains_key(section),
                "missing doctor section {section}"
            );
        }
        assert_eq!(report.sections["optional_connectors"].summary.total, 1);
        let optional = report
            .checks
            .iter()
            .find(|check| check.id == "optional_obsidian_agents")
            .unwrap();
        assert_eq!(optional.group, CheckGroup::OptionalConnectors);
        assert_eq!(
            serde_json::to_value(optional).unwrap()["group"],
            "optional_connectors"
        );
    }

    #[test]
    fn postgres_checksum_mismatch_detail_includes_applied_and_resolved_hashes() {
        let mismatches = vec![crate::db::postgres::MigrationChecksumMismatch {
            version: 1,
            applied_checksum: "oldchecksum".to_string(),
            resolved_checksum: "newchecksum".to_string(),
        }];

        let formatted = format_checksum_mismatches(&mismatches);
        assert!(formatted.contains("version=1"));
        assert!(formatted.contains("applied_checksum=oldchecksum"));
        assert!(formatted.contains("resolved_checksum=newchecksum"));

        let evidence = checksum_mismatch_evidence(&mismatches);
        assert_eq!(evidence[0]["version"], 1);
        assert_eq!(evidence[0]["applied_checksum"], "oldchecksum");
        assert_eq!(evidence[0]["resolved_checksum"], "newchecksum");
    }
}

#[cfg(test)]
mod snapshot_reader_tests;
