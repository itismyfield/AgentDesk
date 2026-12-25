use std::{net::IpAddr, path::PathBuf, process::Command};

use anyhow::{Result, anyhow, bail, ensure};
use reqwest::{Client, Url, redirect::Policy};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    RoutineAction,
    trigger::{CHECK_OUTPUT_LIMIT, CHECK_TIMEOUT, capture},
};

pub const PROMPT: &str = "builtin/prompt";
const WEB: &str = "builtin/watch-web";
const BUILD: &str = "builtin/watch-build";
const MAIL: &str = "builtin/watch-mail";

pub(super) fn recognizes(script: &str) -> bool {
    matches!(script, PROMPT | WEB | BUILD | MAIL)
}

pub(super) fn available() -> impl Iterator<Item = &'static str> {
    [WEB, BUILD]
        .into_iter()
        .chain(mail_command().ok().map(|_| MAIL))
}

pub fn public_target(script: &str, input: &Value) -> Option<String> {
    match script {
        WEB => {
            let url = Url::parse(input["url"].as_str()?).ok()?;
            url.host_str().map(str::to_string)
        }
        BUILD => input["repo"].as_str().map(str::to_string),
        _ => None,
    }
}

fn mail_command() -> Result<PathBuf> {
    std::env::var_os("AGENTDESK_WATCH_MAIL_COMMAND").map(PathBuf::from)
        .filter(|p| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                p.is_absolute() && p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            { p.is_absolute() && p.is_file() }
        })
        .ok_or_else(|| anyhow!("mail_not_connected: set AGENTDESK_WATCH_MAIL_COMMAND to an absolute executable path on this node"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Web {
    url: String,
    expect: Expect,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Expect {
    Status(u16),
    Contains(String),
    Changed(bool),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Build {
    repo: String,
    run_id: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mail {
    from_contains: String,
    subject_contains: String,
    after: Option<chrono::DateTime<chrono::Utc>>,
}

fn prompt_text(input: &Value) -> Result<&str> {
    let prompt = input["prompt"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| anyhow!("prompt must not be blank"))?;
    ensure!(prompt.len() <= 8 * 1024, "prompt exceeds 8 KiB");
    Ok(prompt)
}

pub async fn prepare(
    script: &str,
    input: Option<Value>,
    wake: bool,
    once: bool,
) -> Result<Option<Value>> {
    if script == PROMPT {
        let input = input.ok_or_else(|| anyhow!("prompt is required"))?;
        prompt_text(&input)?;
        return Ok(Some(json!({"check_input": input})));
    }
    let builtin = recognizes(script);
    ensure!(
        !script.starts_with("builtin/watch-") || builtin || script.ends_with(".js"),
        "unknown builtin watch"
    );
    if !builtin && input.is_none() {
        return Ok(None);
    }
    ensure!(!script.is_empty(), "check_input requires script_ref");
    ensure!(!builtin || wake, "builtin watches require wake_on_check");
    let mut input = input.ok_or_else(|| anyhow!("check_input required"))?;
    ensure!(input.to_string().len() <= 2048, "check_input exceeds 2 KiB");
    let mut state = json!({});
    match script {
        WEB => {
            let web: Web = serde_json::from_value(input.clone())?;
            let url = parse_url(&web.url)?;
            match web.expect {
                Expect::Status(100..=599) => {}
                Expect::Contains(text) if !text.is_empty() => {}
                Expect::Changed(true) if once => {
                    let (_, bytes) = read_web(url, true).await?;
                    state["baseline"] = json!(hash(&bytes));
                }
                _ => bail!("invalid expect or changed without one_shot"),
            }
        }
        BUILD => {
            let build: Build = serde_json::from_value(input.clone())?;
            let mut parts = build.repo.split('/');
            ensure!(
                once && build.run_id > 0
                    && parts.clone().count() == 2
                    && parts.all(|part| part.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))),
                "watch-build requires one_shot, owner/repo and positive run_id"
            );
        }
        MAIL => {
            mail_command()?;
            let mail: Mail = serde_json::from_value(input.clone())?;
            ensure!(
                once && !mail.from_contains.trim().is_empty()
                    && !mail.subject_contains.trim().is_empty(),
                "watch-mail requires one_shot and sender and subject filters"
            );
            input["after"] = json!(mail.after.unwrap_or_else(chrono::Utc::now));
        }
        _ => {}
    }
    ensure!(input.to_string().len() <= 2048, "check_input exceeds 2 KiB");
    state["check_input"] = input;
    Ok(Some(state))
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn parse_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw)?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.host().is_some(),
        "HTTPS URL without credentials required"
    );
    if let Ok(ip) = url
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']'])
        .parse()
    {
        ensure!(public(ip), "non-public address");
    }
    Ok(url)
}

fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_documentation()
                && !matches!(
                    v.octets(),
                    [0 | 224..=255, ..] | [100, 64..=127, ..] | [198, 18..=19, ..] | [192, 0, 0, _]
                )
        }
        IpAddr::V6(v) => {
            matches!(v.segments()[0], 0x2000..=0x3fff)
                && !matches!(v.segments(), [0x2002, ..] | [0x2001, 0 | 0xdb8, ..])
        }
    }
}

async fn read_web(mut url: Url, body: bool) -> Result<(u16, Vec<u8>)> {
    tokio::time::timeout(CHECK_TIMEOUT, async {
        for _ in 0..=5 {
            let host = url.host_str().ok_or_else(|| anyhow!("missing host"))?;
            let addresses: Vec<_> = tokio::net::lookup_host((
                host.trim_matches(['[', ']']),
                url.port_or_known_default().unwrap_or(443),
            ))
            .await?
            .collect();
            ensure!(
                !addresses.is_empty() && addresses.iter().all(|a| public(a.ip())),
                "non-public address"
            );
            let client = Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .resolve_to_addrs(host, &addresses)
                .build()?;
            let mut response = client.get(url.clone()).send().await?;
            if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308)
                && let Some(location) = response.headers().get("location")
            {
                url = parse_url(url.join(location.to_str()?)?.as_str())?;
                continue;
            }
            let mut bytes = Vec::new();
            if body {
                ensure!(response.status().is_success(), "web body unavailable");
                while let Some(chunk) = response.chunk().await? {
                    ensure!(
                        bytes.len() + chunk.len() <= CHECK_OUTPUT_LIMIT,
                        "web body exceeds 4 KiB"
                    );
                    bytes.extend_from_slice(&chunk);
                }
            }
            return Ok((response.status().as_u16(), bytes));
        }
        bail!("redirect limit")
    })
    .await?
    .map_err(|_: anyhow::Error| anyhow!("web check failed"))
}

pub(super) async fn evaluate(script: &str, name: &str, state: Value) -> Result<RoutineAction> {
    let input = &state["check_input"];
    if script == PROMPT {
        return RoutineAction::validate(json!({"action": "agent", "prompt": prompt_text(input)?}));
    }
    let mut prompt = name.to_owned();
    let met = match script {
        WEB => {
            let web: Web = serde_json::from_value(input.clone())?;
            let (status, bytes) = read_web(
                parse_url(&web.url)?,
                !matches!(web.expect, Expect::Status(_)),
            )
            .await?;
            match web.expect {
                Expect::Status(code) => status == code,
                Expect::Contains(text) => String::from_utf8_lossy(&bytes).contains(&text),
                Expect::Changed(true) => state["baseline"]
                    .as_str()
                    .is_some_and(|s| s != hash(&bytes)),
                _ => bail!("invalid web condition"),
            }
        }
        BUILD => {
            let build: Build = serde_json::from_value(input.clone())?;
            let result = tokio::task::spawn_blocking(move || {
                let mut cmd = Command::new("gh");
                cmd.args([
                    "run",
                    "view",
                    &build.run_id.to_string(),
                    "--repo",
                    &build.repo,
                    "--json",
                    "status,conclusion",
                ]);
                capture(cmd, None)
            })
            .await?
            .map_err(anyhow::Error::msg)?;
            ensure!(
                result.status.success() && result.stdout.bytes.len() <= CHECK_OUTPUT_LIMIT,
                "gh run view failed"
            );
            let run: Value = serde_json::from_slice(&result.stdout.bytes)?;
            let status = run["status"]
                .as_str()
                .ok_or_else(|| anyhow!("missing status"))?;
            if status == "completed" {
                let conclusion = run["conclusion"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing conclusion"))?;
                prompt.push_str(&format!("\nBuild result: {conclusion}"));
            }
            status == "completed"
        }
        MAIL => {
            let cmd = Command::new(mail_command()?);
            let result =
                tokio::task::spawn_blocking(move || capture(cmd, state.get("check_input")))
                    .await?
                    .map_err(anyhow::Error::msg)?;
            match result.status.code() {
                Some(0) => true,
                Some(1) => false,
                _ => bail!("mail check failed"),
            }
        }
        _ => bail!("unknown builtin watch"),
    };
    RoutineAction::validate(if met {
        json!({"action":"agent","prompt":prompt})
    } else {
        json!({"action":"skip","reason":"check_not_met"})
    })
}
