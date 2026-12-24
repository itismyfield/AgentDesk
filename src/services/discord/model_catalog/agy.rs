use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::effort::LEVELS;
use crate::services::agy_acp::effort_suffix;

const TIMEOUT: Duration = Duration::from_secs(15);
const FRESH: Duration = Duration::from_secs(10 * 60);
const RETRY: Duration = Duration::from_secs(30);

type Models = Vec<(String, String)>;
type Listed = Option<(Instant, Models)>;
static LISTED: Mutex<Listed> = Mutex::new(None);

fn listed() -> MutexGuard<'static, Listed> {
    LISTED.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn resolved_models() -> Models {
    #[cfg(test)]
    if std::env::var_os("AGENTDESK_AGY_PATH").is_none() {
        return Vec::new();
    }
    let mut cache = listed();
    let Some((read_at, models)) = cache.as_mut() else {
        let models = read_models();
        *cache = Some((Instant::now(), models.clone()));
        return models;
    };
    let lifetime = if models.is_empty() { RETRY } else { FRESH };
    if read_at.elapsed() >= lifetime {
        *read_at = Instant::now();
        std::thread::spawn(|| {
            let models = read_models();
            if !models.is_empty() {
                *listed() = Some((Instant::now(), models));
            }
        });
    }
    models.clone()
}

fn read_models() -> Models {
    run_agy_models().map_or_else(
        |error| {
            tracing::warn!(%error, "agy models could not be read");
            Vec::new()
        },
        |raw| parse(&raw),
    )
}

fn run_agy_models() -> Result<String, String> {
    let mut command = crate::services::platform::agy_command()?;
    crate::services::process::configure_child_process_group(&mut command);
    let child = command
        .arg("models")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("spawn: {error}"))?;
    let output = crate::services::process::wait_with_output_timeout(child, TIMEOUT, "agy models")?;
    if !output.status.success() {
        return Err(format!("agy models exited with {}", output.status));
    }
    String::from_utf8(output.stdout).map_err(|error| error.to_string())
}

fn parse(raw: &str) -> Models {
    raw.lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(value, name)| (value.to_string(), name.trim().to_string()))
        .collect()
}

fn family(model: &str) -> &str {
    effort_suffix(model).map_or(model, |level| &model[..model.len() - level.len() - 1])
}

pub(in crate::services::discord) fn supported_efforts(
    model: Option<&str>,
) -> Result<Vec<String>, String> {
    let models = resolved_models();
    if models.is_empty() {
        return Err("agy 모델 목록을 읽지 못해 effort 지원을 확인하지 못했습니다.".into());
    }
    let offered: Vec<&str> = models
        .iter()
        .filter(|(value, _)| model.is_none_or(|model| family(model) == family(value)))
        .filter_map(|(value, _)| effort_suffix(value))
        .collect();
    if offered.is_empty() {
        return Err("현재 채널 agy 모델에는 고를 수 있는 effort 단계가 없습니다.".into());
    }
    Ok(LEVELS
        .into_iter()
        .filter(|level| offered.contains(level))
        .map(str::to_string)
        .collect())
}
