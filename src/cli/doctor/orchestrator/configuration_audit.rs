use super::{Check, CheckGroup, CheckTemplate};
use crate::services::skills_manifest_audit as skills;
use std::path::Path;

pub(super) fn checks(cfg: &crate::config::Config) -> Vec<Check> {
    let prompt = match crate::config::runtime_root() {
        Some(root) => prompt_api_routes_check(
            &root.join("workspaces").join("agentdesk"),
            &crate::runtime_layout::managed_agents_root(&root),
        ),
        None => prompt_result(None, "실행 폴더를 찾지 못했어요.".into()),
    };
    vec![prompt, skill_manifest_check(&doctor_manifest_report(cfg))]
}

fn prompt_api_routes_check(repo: &Path, prompts: &Path) -> Check {
    prompt_api_routes_check_with_timeout(repo, prompts, std::time::Duration::from_secs(10))
}

fn prompt_api_routes_check_with_timeout(
    repo: &Path,
    prompts: &Path,
    timeout: std::time::Duration,
) -> Check {
    let output = std::process::Command::new("python3")
        .arg(repo.join("scripts/check_prompt_api_routes.py"))
        .arg("--repo")
        .arg(repo)
        .arg("--prompts")
        .arg(prompts)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn();
    let (code, detail) = match output {
        Ok(mut child) => {
            let Some(mut stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                return prompt_result(None, "검사 출력이 없어요.".into());
            };
            let reader = std::thread::spawn(move || {
                use std::io::Read;
                let mut bytes = Vec::new();
                stdout.read_to_end(&mut bytes).map(|_| bytes)
            });
            let started = std::time::Instant::now();
            let outcome = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Ok(None) if started.elapsed() < timeout => {
                        std::thread::sleep(std::time::Duration::from_millis(10))
                    }
                    result => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(match result {
                            Err(error) => error.to_string(),
                            _ => "검사 시간이 초과됐어요.".into(),
                        });
                    }
                }
            };
            let bytes = reader.join().ok().and_then(Result::ok);
            match (outcome, bytes) {
                (Ok(status), Some(bytes)) => (
                    status.code(),
                    String::from_utf8_lossy(&bytes).trim().to_string(),
                ),
                (Err(error), _) => (None, error),
                _ => (None, "검사 결과를 읽지 못했어요.".into()),
            }
        }
        Err(error) => (None, error.to_string()),
    };
    prompt_result(code, detail).with_path(prompts.display().to_string())
}

fn prompt_result(code: Option<i32>, output: String) -> Check {
    let detail = if matches!(code, Some(0 | 1)) {
        output
    } else {
        match output.trim() {
            "inspection_unavailable" => "검사 결과를 확인하지 못했어요.".into(),
            "inspection_unavailable: no_prompt_files" => "검사할 프롬프트 파일이 없어요.".into(),
            reason => format!("검사 결과를 확인하지 못했어요. {reason}"),
        }
    };
    let tmpl = CheckTemplate::new("prompt_api_routes", CheckGroup::Core, "Prompt API Routes")
        .with_subsystem("config_audit");
    if code == Some(0) {
        tmpl.ok(detail)
    } else {
        tmpl.warn(
            detail,
            "실행 폴더의 config/agents 사본과 workspaces/agentdesk의 API 목록 JSON 파일을 확인해 주세요.",
        )
    }
}

fn doctor_manifest_report(cfg: &crate::config::Config) -> skills::ManifestAuditReport {
    let Ok(runtime) = super::build_check_runtime() else {
        return skills::audit_skill_manifest_agents(skills::unavailable_manifest_audit_request(
            cfg,
        ));
    };
    runtime.block_on(async {
        let pool = match crate::services::settings::startup::connect_options(cfg) {
            Ok(Some(options)) => tokio::time::timeout(
                std::time::Duration::from_secs(2),
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(1)
                    .connect_with(options),
            )
            .await
            .ok()
            .and_then(Result::ok),
            _ => None,
        };
        let request = match pool.as_ref() {
            Some(pool) => skills::manifest_audit_request(cfg, pool).await,
            None => skills::unavailable_manifest_audit_request(cfg),
        };
        let report = skills::audit_skill_manifest_agents(request);
        if let Some(pool) = pool {
            pool.close().await;
        }
        report
    })
}

fn skill_manifest_check(report: &skills::ManifestAuditReport) -> Check {
    let evidence = report.to_json();
    let tmpl = CheckTemplate::new("skill_manifest", CheckGroup::Core, "Skill Manifest")
        .with_subsystem("config_audit")
        .with_evidence(evidence.clone());
    match report.warning() {
        None => tmpl.ok("findings=0"),
        Some(_) => tmpl.warn(
            format!("skill manifest audit: {evidence}"),
            "Review manifest agents and unlisted SKILL.md directories; audit_skipped/inspection_errors mean inspection unavailable.",
        ),
    }
}

#[cfg(test)]
#[path = "configuration_audit_tests.rs"]
mod tests;
