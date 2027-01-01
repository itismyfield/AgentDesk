use super::work;
use crate::config::WorkspaceConfig;
use crate::services::process::{GroupStop, capture_group_output, configure_child_process_group};
use anyhow::{Result, anyhow, ensure};
use serde_json::{Value, json};
use std::io::Seek;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;

const LIMIT: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Adapter {
    program: PathBuf,
    args: Vec<String>,
    pub hash: String,
}

impl Adapter {
    pub fn here(space: &WorkspaceConfig, name: &str, node: &str) -> Option<Self> {
        if !space.nodes.is_empty() && !space.nodes.iter().any(|n| n == node) {
            return None;
        }
        let cloud = space.clouds.get(name)?;
        let tool = space.tools.get(&cloud.tool)?;
        let program = space.executable(tool)?;
        let dir = crate::utils::format::expand_tilde_string(&space.tools_dir);
        let program = which::which_in(program, None::<&str>, ".")
            .ok()?
            .canonicalize()
            .ok()?;
        if !program.starts_with(std::fs::canonicalize(dir).ok()?) {
            return None;
        }
        Some(Self {
            program,
            args: tool.argv.get(1..)?.to_vec(),
            hash: space.cloud_tool_hash(name)?,
        })
    }

    pub async fn call(
        &self,
        action: &'static str,
        id: Uuid,
        entry: Value,
        lease: Instant,
    ) -> Result<Value> {
        let program = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut input = tempfile::tempfile()?;
            serde_json::to_writer(&mut input, &json!({"action":action, "runs":[entry]}))?;
            input.rewind()?;
            let mut cmd = Command::new(program.program);
            cmd.args(program.args)
                .current_dir(std::env::temp_dir())
                .env_clear()
                .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
                .stdin(input)
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            configure_child_process_group(&mut cmd);
            ensure!(
                lease.saturating_duration_since(Instant::now()) > Duration::from_secs(130),
                "cloud lease is expiring"
            );
            let output =
                capture_group_output(cmd.spawn()?, Duration::from_secs(120), LIMIT, || false)?;
            ensure!(
                output.stop == GroupStop::Exited
                    && output.status.success()
                    && output.stdout.dropped() == 0
                    && !output.capture_incomplete,
                "cloud tool did not finish"
            );
            let reply: Value = serde_json::from_slice(&output.stdout.bytes)?;
            let rows = reply["results"].as_object().filter(|r| r.len() == 1);
            rows.and_then(|r| r.get(&id.to_string()))
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| anyhow!("cloud tool did not identify this run"))
        })
        .await?
    }
}

fn https(raw: &str) -> bool {
    if raw.len() > 2048 || !work::safe_cloud_text(raw) {
        return false;
    }
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    let Some(url::Host::Domain(host)) = url.host() else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.port().is_none()
        && host.contains('.')
        && ![
            ".local",
            ".internal",
            ".localhost",
            ".lan",
            ".home.arpa",
            ".corp",
        ]
        .iter()
        .any(|end| host.trim_end_matches('.').ends_with(end))
        && !raw.chars().any(|ch| ch.is_control() || ch.is_whitespace())
}

pub(super) fn handle(reply: &Value) -> Option<Value> {
    let source = reply.get("handle")?.as_object()?;
    let mut out = serde_json::Map::new();
    if let Some(session) = source.get("session").and_then(Value::as_str) {
        if !session.is_empty()
            && session.len() <= 200
            && session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b))
            && work::safe_cloud_text(session)
        {
            out.insert("session".to_owned(), json!(session));
        }
    }
    if let Some(link) = source
        .get("url")
        .and_then(Value::as_str)
        .filter(|link| https(link))
    {
        out.insert("url".to_owned(), json!(link));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

pub(super) fn why(reply: &Value) -> String {
    let reason = reply["reason"].as_str().map(str::trim).unwrap_or_default();
    let reason = crate::utils::redact::redact_known_secrets(reason);
    if reason.is_empty()
        || !work::public_cloud_text(&reason)
        || reason.chars().any(char::is_control)
    {
        return "클라우드 도구에서 실패를 알렸어요.".to_owned();
    }
    crate::utils::format::safe_prefix(&reason, 400).to_owned()
}
