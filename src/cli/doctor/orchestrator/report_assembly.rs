use std::collections::BTreeMap;

use super::{
    Check, CheckGroup, CheckStatus, DoctorCheckReport, DoctorFixReport, DoctorOptions,
    DoctorProfile, DoctorReport, DoctorSectionReport, DoctorSummary, FixAction, RunContext,
    repair_response,
};

fn summarize_checks(checks: &[Check]) -> DoctorSummary {
    let mut passed = 0;
    let mut warned = 0;
    let mut failed = 0;

    for check in checks {
        match check.status {
            CheckStatus::Pass => passed += 1,
            CheckStatus::Warn => warned += 1,
            CheckStatus::Fail => failed += 1,
        }
    }

    DoctorSummary {
        passed,
        warned,
        failed,
        total: checks.len(),
    }
}

fn doctor_summary_status(summary: &DoctorSummary) -> &'static str {
    if summary.failed > 0 {
        "fail"
    } else if summary.warned > 0 {
        "warn"
    } else {
        "pass"
    }
}

fn build_doctor_sections(checks: &[Check]) -> BTreeMap<&'static str, DoctorSectionReport> {
    const SECTION_NAMES: [&str; 4] = ["core", "config", "launchd", "optional_connectors"];

    let mut sections = BTreeMap::new();
    for section in SECTION_NAMES {
        let section_checks = checks
            .iter()
            .filter(|check| doctor_section_includes_check(section, check))
            .cloned()
            .collect::<Vec<_>>();
        let summary = summarize_checks(&section_checks);
        sections.insert(
            section,
            DoctorSectionReport {
                status: doctor_summary_status(&summary),
                summary,
                check_ids: section_checks.iter().map(|check| check.id).collect(),
            },
        );
    }
    sections
}

fn doctor_section_includes_check(section: &str, check: &Check) -> bool {
    match section {
        "core" => matches!(check.group, CheckGroup::Core),
        "config" => {
            check.subsystem.contains("config")
                || check.id.contains("config")
                || check.id.contains("runtime")
        }
        "launchd" => {
            check.subsystem.contains("launchd")
                || check.id.contains("launchd")
                || check.detail.contains("launchd")
        }
        "optional_connectors" => matches!(check.group, CheckGroup::OptionalConnectors),
        _ => false,
    }
}

pub(super) fn build_json_report(
    options: &DoctorOptions,
    checks: &[Check],
    actions: &[FixAction],
) -> DoctorReport {
    let checks = [checks, &repair_response::verification_checks(actions)].concat();
    let summary = summarize_checks(&checks);
    let sections = build_doctor_sections(&checks);
    let checks = checks
        .iter()
        .map(|check| DoctorCheckReport {
            id: check.id,
            group: check.group.as_str(),
            name: check.name,
            status: check.status.as_str(),
            severity: check.severity.as_str(),
            subsystem: check.subsystem,
            ok: matches!(check.status, CheckStatus::Pass),
            detail: check.detail.clone(),
            guidance: check.guidance.clone(),
            path: check.path.clone(),
            expected: check.expected.clone(),
            actual: check.actual.clone(),
            next_steps: check.next_steps.clone(),
            evidence: check.evidence.clone(),
            fix_safety: check.fix_safety.as_str(),
            security_exposure: check.security_exposure.as_str(),
        })
        .collect();
    let fixes = actions
        .iter()
        .map(|action| DoctorFixReport {
            id: action.id,
            name: action.name,
            status: action.status,
            ok: action.ok,
            detail: action.detail.clone(),
            skipped: action.skipped,
            requires_explicit_consent: action.requires_explicit_consent,
            fix_safety: action.fix_safety.as_str(),
            safety_gate: action.safety_gate,
            skipped_reason: action.skipped_reason.clone(),
            evidence: action.evidence.clone(),
        })
        .collect::<Vec<_>>();
    let fix_applied = fixes.iter().any(|action| !action.skipped && action.ok);

    DoctorReport {
        version: env!("CARGO_PKG_VERSION"),
        ok: summary.failed == 0,
        fix_requested: options.fix,
        fix_applied,
        run_context: options.run_context.as_str(),
        artifact_path: options
            .artifact_path
            .as_ref()
            .map(|path| path.display().to_string()),
        profile: options.profile.map(DoctorProfile::as_str),
        summary,
        sections,
        checks,
        auto_fixes: if matches!(options.run_context, RunContext::StartupOnce) {
            fixes.clone()
        } else {
            Vec::new()
        },
        fixes,
    }
}
