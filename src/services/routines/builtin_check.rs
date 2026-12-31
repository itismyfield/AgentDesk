use std::{net::IpAddr, path::PathBuf, process::Command};

use anyhow::{Result, anyhow, bail, ensure};
use reqwest::{Client, Response, Url, redirect::Policy};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    RoutineAction,
    execution_mode::PROMPT,
    trigger::{CHECK_OUTPUT_LIMIT, CHECK_TIMEOUT, WakeFailure, capture},
};

const WEB: &str = "builtin/watch-web";
const WEB_LIMIT_MIB: usize = 2;
pub(super) const WEB_PRIVATE: &str = "비공개 주소는 감시할 수 없어요.";
pub(super) const WEB_OPEN_ERROR: &str = "웹 페이지를 열 수 없어요.";
pub(super) const WEB_TIMEOUT: &str = "검사 시간이 초과됐어요.";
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
    match script {
        WEB => return register_web(input, once, fetch_web).await.map(Some),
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
    Ok(Some(json!({"check_input": input})))
}

async fn register_web(
    input: Value,
    once: bool,
    fetch: impl AsyncFnOnce(Url) -> Result<Response>,
) -> Result<Value> {
    let web: Web = serde_json::from_value(input.clone())?;
    let url = parse_url(&web.url)?;
    let mut state = json!({"check_input": input});
    match web.expect {
        Expect::Status(100..=599) => {}
        Expect::Contains(text) if !text.is_empty() => {}
        Expect::Changed(true) if once => {
            let (_, digest) = read_web(fetch(url), &web.expect).await?;
            state["baseline"] = json!(digest);
        }
        _ => bail!("invalid expect or changed without one_shot"),
    }
    Ok(state)
}

fn parse_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow!(WEB_OPEN_ERROR))?;
    let host = url.host_str().ok_or_else(|| anyhow!(WEB_OPEN_ERROR))?;
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        "사용자 이름과 비밀번호가 없는 HTTPS 주소를 입력해 주세요."
    );
    if let Ok(ip) = host.trim_matches(['[', ']']).parse() {
        ensure!(public(ip), WEB_PRIVATE);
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

fn unresponsive(reason: &str) -> WakeFailure {
    WakeFailure(reason.into(), true)
}

fn web_error(error: reqwest::Error) -> anyhow::Error {
    match error {
        e if e.is_timeout() => unresponsive(WEB_TIMEOUT).into(),
        e if e.is_connect() => unresponsive(WEB_OPEN_ERROR).into(),
        _ => anyhow!(WEB_OPEN_ERROR),
    }
}

async fn fetch_web(mut url: Url) -> Result<Response> {
    for _ in 0..=5 {
        let host = url.host_str().ok_or_else(|| anyhow!(WEB_OPEN_ERROR))?;
        let target = (host.trim_matches(['[', ']']), url.port().unwrap_or(443));
        let addresses: Vec<_> = tokio::net::lookup_host(target)
            .await
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::TimedOut => unresponsive(WEB_TIMEOUT),
                _ => unresponsive(WEB_OPEN_ERROR),
            })?
            .collect();
        ensure!(!addresses.is_empty(), unresponsive(WEB_OPEN_ERROR));
        ensure!(addresses.iter().all(|a| public(a.ip())), WEB_PRIVATE);
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .resolve_to_addrs(host, &addresses)
            .build()
            .map_err(web_error)?;
        let response = client.get(url.clone()).send().await.map_err(web_error)?;
        if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308)
            && let Some(location) = response.headers().get("location")
        {
            let target = location.to_str().ok().and_then(|s| url.join(s).ok());
            url = parse_url(target.ok_or_else(|| anyhow!(WEB_OPEN_ERROR))?.as_str())?;
            continue;
        }
        return Ok(response);
    }
    bail!(WEB_OPEN_ERROR)
}

async fn read_web(
    fetch: impl Future<Output = Result<Response>>,
    expect: &Expect,
) -> Result<(u16, String)> {
    tokio::time::timeout(CHECK_TIMEOUT, async {
        let mut response = fetch.await?;
        let status = response.status();
        if matches!(expect, Expect::Status(_)) {
            return Ok((status.as_u16(), String::new()));
        }
        ensure!(status.is_success(), "{WEB_OPEN_ERROR} (HTTP {status})");
        let mut remaining = WEB_LIMIT_MIB * 1024 * 1024;
        let mut digest = Sha256::new();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(web_error)? {
            remaining = remaining
                .checked_sub(chunk.len())
                .ok_or_else(|| anyhow!("페이지 본문이 {WEB_LIMIT_MIB} MiB를 넘어요."))?;
            if matches!(expect, Expect::Changed(_)) {
                digest.update(chunk);
            } else {
                bytes.extend_from_slice(&chunk);
            }
        }
        let content = match expect {
            Expect::Changed(_) => format!("{:x}", digest.finalize()),
            _ => String::from_utf8(bytes)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        };
        Ok((status.as_u16(), content))
    })
    .await
    .map_err(|_| unresponsive(WEB_TIMEOUT))?
}

pub(super) async fn evaluate(script: &str, name: &str, state: Value) -> Result<RoutineAction> {
    evaluate_with_fetch(script, name, state, fetch_web).await
}

async fn evaluate_with_fetch(
    script: &str,
    name: &str,
    state: Value,
    fetch: impl AsyncFnOnce(Url) -> Result<Response>,
) -> Result<RoutineAction> {
    let input = &state["check_input"];
    if script == PROMPT {
        return RoutineAction::validate(json!({"action": "agent", "prompt": prompt_text(input)?}));
    }
    let capture_error = |reason: &'static str| match reason {
        "timeout" => anyhow!(unresponsive(WEB_TIMEOUT)),
        _ => anyhow!(reason),
    };
    let mut checkpoint = None;
    let matched = match script {
        WEB => {
            let web: Web = serde_json::from_value(input.clone())?;
            let url = parse_url(&web.url)?;
            let origin = url.origin().ascii_serialization();
            let (status, content) = read_web(fetch(url), &web.expect).await?;
            let condition = match web.expect {
                Expect::Status(code) => (status == code).then_some("status matched"),
                Expect::Contains(text) => content.contains(&text).then_some("text found"),
                Expect::Changed(true) => {
                    checkpoint = state["baseline"]
                        .as_str()
                        .filter(|s| *s != content)
                        .map(|_| json!({"baseline": content}));
                    checkpoint.as_ref().map(|_| "content changed")
                }
                _ => bail!("invalid web condition"),
            };
            condition.map(|reason| format!("Web origin {origin} (HTTP {status}): {reason}"))
        }
        BUILD => {
            let Build { repo, run_id } = serde_json::from_value(input.clone())?;
            let mut cmd = Command::new("gh");
            cmd.args(["run", "view", &run_id.to_string(), "--repo", &repo]);
            cmd.args(["--json", "status,conclusion"]);
            let result = tokio::task::spawn_blocking(move || capture(cmd, None))
                .await?
                .map_err(capture_error)?;
            ensure!(
                result.status.success() && result.stdout.bytes.len() <= CHECK_OUTPUT_LIMIT,
                "gh run view failed"
            );
            let run: Value = serde_json::from_slice(&result.stdout.bytes)?;
            match run["status"].as_str() {
                Some("completed") => {
                    let conclusion = run["conclusion"]
                        .as_str()
                        .ok_or_else(|| anyhow!("missing conclusion"))?;
                    Some(format!("Build {repo} run {run_id} completed: {conclusion}"))
                }
                Some(_) => None,
                None => bail!("missing status"),
            }
        }
        MAIL => {
            let cmd = Command::new(mail_command()?);
            let result =
                tokio::task::spawn_blocking(move || capture(cmd, state.get("check_input")))
                    .await?
                    .map_err(capture_error)?;
            match result.status.code() {
                Some(0) => Some("Mail matched the sender, subject and time filters".into()),
                Some(1) => None,
                _ => bail!("mail check failed"),
            }
        }
        _ => bail!("unknown builtin watch"),
    };
    let Some(detail) = matched else {
        return RoutineAction::validate(json!({"action":"skip","reason":"check_not_met"}));
    };
    let prompt = format!("{name}\n{detail}");
    RoutineAction::validate(json!({"action":"agent","prompt":prompt,"checkpoint":checkpoint}))
        .map(|action| action.with_detection(&detail))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(
        status: u16,
        body: impl Into<reqwest::Body>,
    ) -> impl AsyncFnOnce(Url) -> Result<Response> {
        let body: reqwest::Body = body.into();
        let response = axum::http::Response::builder()
            .status(status)
            .body(body)
            .unwrap();
        async move |_| Ok(response.into())
    }

    fn chunks(first: Vec<u8>, last: Vec<u8>) -> reqwest::Body {
        reqwest::Body::wrap_stream(futures::stream::iter([
            Ok::<_, std::io::Error>(first),
            Ok(last),
        ]))
    }

    async fn register(
        url: &str,
        fetch: impl AsyncFnOnce(Url) -> Result<Response>,
    ) -> Result<Value> {
        let input = json!({"url":url,"expect":{"changed":true}});
        register_web(input, true, fetch).await
    }

    #[tokio::test]
    async fn web_watch_accepts_large_pages_without_waking_existing_watches() {
        let bytes = vec![0xff; 2 * 1024 * 1024];
        let original = format!("{:x}", Sha256::digest(&bytes));
        let body = chunks(bytes[..4096].to_vec(), bytes[4096..].to_vec());
        let state = register("https://example.org/", page(200, body))
            .await
            .unwrap();
        assert_eq!(state["baseline"], original);
        let quiet = evaluate_with_fetch(WEB, "감시", state.clone(), page(200, bytes))
            .await
            .unwrap();
        assert!(matches!(quiet, RoutineAction::Skip { .. }));
        let alert = evaluate_with_fetch(WEB, "감시", state, page(200, "새 소식"))
            .await
            .unwrap();
        let RoutineAction::Agent {
            checkpoint: Some(checkpoint),
            ..
        } = alert
        else {
            panic!("expected delivery with the new digest");
        };
        assert_eq!(
            checkpoint["baseline"],
            format!("{:x}", Sha256::digest("새 소식"))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_web_watch_is_an_expected_failure() {
        let stalled =
            reqwest::Body::wrap_stream(futures::stream::pending::<std::io::Result<Vec<u8>>>());
        let state = json!({"check_input":{"url":"https://example.org/","expect":{"contains":"x"}}});
        let error = evaluate_with_fetch(WEB, "감시", state, page(200, stalled))
            .await
            .unwrap_err();
        assert!(
            error
                .downcast_ref::<crate::services::routines::trigger::WakeFailure>()
                .is_some_and(|e| e.1)
        );
        assert_eq!(error.to_string(), WEB_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn web_watch_registration_distinguishes_failures_without_leaking_secrets() {
        let url = "https://example.org/?key=private-query";
        let stalled =
            reqwest::Body::wrap_stream(futures::stream::pending::<std::io::Result<Vec<u8>>>());
        let too_large = chunks(vec![b'x'; 2 * 1024 * 1024], vec![b'y']);
        for (result, reason) in [
            (register(url, page(403, "private-body")).await, "HTTP 403"),
            (register(url, page(200, too_large)).await, "2 MiB"),
            (
                register("https://127.0.0.1/?key=private-query", page(200, "")).await,
                "비공개 주소",
            ),
            (register(url, page(200, stalled)).await, "시간이 초과"),
        ] {
            let message = result.unwrap_err().to_string();
            assert!(message.contains(reason), "{message}");
            assert!(!message.contains("private"), "{message}");
        }
    }

    #[tokio::test]
    async fn web_watch_wakes_with_public_match_details_only() {
        let url = "https://example.org/private-path?key=private-query#private-fragment";
        let input = json!({"url":url,"expect":{"contains":"private-text"}});
        let state = prepare(WEB, Some(input), true, true)
            .await
            .unwrap()
            .unwrap();
        let mut first = vec![b'a'; 4096];
        first.extend_from_slice(b"private-");
        let body = chunks(first, b"text".to_vec());
        let oversized = chunks(b"private-text".to_vec(), vec![b'x'; 2 * 1024 * 1024]);
        let rejected = evaluate_with_fetch(WEB, "감시", state.clone(), page(200, oversized)).await;
        assert!(rejected.unwrap_err().to_string().contains("2 MiB"));
        let action = evaluate_with_fetch(WEB, "요약해 알리기", state, page(200, body))
            .await
            .unwrap();
        let RoutineAction::Agent {
            prompt, detection, ..
        } = action
        else {
            panic!("expected a matching watch to wake the agent");
        };
        let (task, detail) = prompt.split_once('\n').unwrap();
        assert_eq!(task, "요약해 알리기");
        assert_eq!(detection.as_deref(), Some(detail));
        assert!(detail.contains("https://example.org") && detail.contains("HTTP 200"));
        assert!(detail.contains("text found"));
        assert!(!detail.contains("private"));
    }
}
