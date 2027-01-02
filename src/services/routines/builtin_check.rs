mod build;

use std::{net::IpAddr, path::PathBuf, process::Command};

use anyhow::{Result, anyhow, bail, ensure};
use reqwest::{Client, Response, Url, redirect::Policy};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    RoutineAction,
    execution_mode::{BUILD, MAIL, PROMPT, WEB},
    trigger::{CHECK_OUTPUT_LIMIT, CHECK_TIMEOUT, WakeFailure, capture, capture_error},
};

const WEB_LIMIT_MIB: usize = 2;
pub(super) const WEB_PRIVATE: &str = "비공개 주소는 감시할 수 없어요.";
pub(super) const WEB_HTTPS: &str = "사용자 이름과 비밀번호가 없는 HTTPS 주소를 입력해 주세요.";
pub(super) const WEB_OPEN_ERROR: &str = "웹 페이지를 열 수 없어요.";
pub(super) use super::trigger::CHECK_TIMEOUT_MESSAGE as WEB_TIMEOUT;
pub const WEB_UNREACHABLE: &str = "지금은 접속되지 않아요.";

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

impl Expect {
    fn matched(&self, page: Option<&(u16, String)>) -> bool {
        match (self, page) {
            (Self::Status(code), Some((status, _))) => status == code,
            (Self::Contains(text), Some((_, content))) => content.contains(text),
            _ => false,
        }
    }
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
    let mut seed = None;
    match script {
        WEB => return register_web(input, once, fetch_web).await.map(Some),
        BUILD => seed = build::baseline(&input, once).await?,
        MAIL => {
            mail_command()?;
            let mail: Mail = serde_json::from_value(input.clone())?;
            ensure!(
                !mail.from_contains.trim().is_empty() && !mail.subject_contains.trim().is_empty(),
                "watch-mail requires sender and subject filters"
            );
            input["after"] = json!(mail.after.unwrap_or_else(chrono::Utc::now));
            if !once {
                seed = Some(json!({"seq":0,"mail":{"received_at":input["after"],"id":""}}));
            }
        }
        _ => {}
    }
    ensure!(input.to_string().len() <= 2048, "check_input exceeds 2 KiB");
    let mut state = json!({"check_input":input});
    if let Some(seed) = seed {
        state["initial_progress"] = seed;
    }
    Ok(Some(state))
}

async fn register_web(
    input: Value,
    once: bool,
    fetch: impl AsyncFnOnce(Url) -> Result<Response>,
) -> Result<Value> {
    let web: Web = serde_json::from_value(input.clone())?;
    let url = parse_url(&web.url)?;
    let mut state = json!({"check_input": input});
    ensure!(
        matches!(
            &web.expect,
            Expect::Status(100..=599) | Expect::Changed(true)
        ) || matches!(&web.expect, Expect::Contains(text) if !text.is_empty()),
        "invalid web condition"
    );
    if !once || matches!(web.expect, Expect::Changed(true)) {
        let page = read_web(fetch(url), &web.expect, !once).await?;
        match (&web.expect, &page) {
            (Expect::Changed(_), Some((_, content))) if once => state["baseline"] = json!(content),
            (Expect::Changed(_), Some((_, content))) => {
                state["initial_progress"] = json!({"seq":0,"baseline":content});
            }
            (expect, page) => {
                state["initial_progress"] =
                    json!({"seq":0,"matched":expect.matched(page.as_ref())});
            }
        }
        if page.is_none() {
            state["initial_result"] = json!(WEB_UNREACHABLE);
        }
    }
    Ok(state)
}

fn parse_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow!(WEB_OPEN_ERROR))?;
    let host = url.host_str().ok_or_else(|| anyhow!(WEB_OPEN_ERROR))?;
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        WEB_HTTPS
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

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct PageRefused(String);

fn unreadable(detail: &str) -> String {
    format!("{WEB_OPEN_ERROR} ({detail})")
}

fn web_error(error: reqwest::Error) -> anyhow::Error {
    match error {
        e if e.is_builder() => anyhow!(WEB_OPEN_ERROR),
        e if e.is_timeout() => unresponsive(WEB_TIMEOUT).into(),
        e if e.is_connect() => unresponsive(&unreadable("연결하지 못함")).into(),
        _ => PageRefused(unreadable("응답을 읽지 못함")).into(),
    }
}

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    pub static WATCH_PAGE_FOR_TEST: &'static str;
    pub static WATCH_STATUS_FOR_TEST: u16;
}

async fn fetch_web(mut url: Url) -> Result<Response> {
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(body) = WATCH_PAGE_FOR_TEST.try_with(|body| *body) {
        let mut page = axum::http::Response::new(reqwest::Body::from(body));
        if let Ok(status) = WATCH_STATUS_FOR_TEST.try_with(|status| *status) {
            *page.status_mut() = axum::http::StatusCode::from_u16(status)?;
        }
        return Ok(page.into());
    }
    let moved = || PageRefused(unreadable("옮겨 간 주소를 열지 못함"));
    for _ in 0..=5 {
        let host = url.host_str().ok_or_else(|| anyhow!(WEB_OPEN_ERROR))?;
        let unnamed = || unresponsive(&unreadable("주소 이름을 찾지 못함"));
        let target = (host.trim_matches(['[', ']']), url.port().unwrap_or(443));
        let addresses: Vec<_> = tokio::net::lookup_host(target)
            .await
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::TimedOut => unresponsive(WEB_TIMEOUT),
                _ => unnamed(),
            })?
            .collect();
        ensure!(!addresses.is_empty(), unnamed());
        ensure!(
            addresses.iter().all(|a| public(a.ip())),
            PageRefused(WEB_PRIVATE.into())
        );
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
            url = parse_url(target.ok_or_else(moved)?.as_str())
                .map_err(|error| PageRefused(error.to_string()))?;
            continue;
        }
        return Ok(response);
    }
    Err(moved().into())
}

async fn read_web(
    fetch: impl Future<Output = Result<Response>>,
    expect: &Expect,
    repeating: bool,
) -> Result<Option<(u16, String)>> {
    let deadline = tokio::time::Instant::now() + CHECK_TIMEOUT;
    let mut response = match tokio::time::timeout_at(deadline, fetch)
        .await
        .unwrap_or_else(|_| Err(unresponsive(WEB_TIMEOUT).into()))
    {
        Err(e) if repeating && !matches!(expect, Expect::Changed(_)) && e.is::<WakeFailure>() => {
            return Ok(None);
        }
        response => response?,
    };
    tokio::time::timeout_at(deadline, async {
        let status = response.status();
        if matches!(expect, Expect::Status(_)) {
            return Ok(Some((status.as_u16(), String::new())));
        }
        ensure!(
            status.is_success(),
            PageRefused(unreadable(&format!("HTTP {}", status.as_u16())))
        );
        let mut remaining = WEB_LIMIT_MIB * 1024 * 1024;
        let mut digest = Sha256::new();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(web_error)? {
            remaining = remaining.checked_sub(chunk.len()).ok_or_else(|| {
                PageRefused(unreadable(&format!("본문이 {WEB_LIMIT_MIB} MiB를 넘음")))
            })?;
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
        Ok(Some((status.as_u16(), content)))
    })
    .await
    .map_err(|_| unresponsive(WEB_TIMEOUT))?
}

fn mail_cursor(cursor: &Value, bytes: &[u8]) -> Result<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Cursor {
        received_at: chrono::DateTime<chrono::Utc>,
        id: String,
    }
    let valid = || anyhow!("invalid mail cursor");
    let text = std::str::from_utf8(bytes).map_err(|_| valid())?;
    ensure!(text.lines().count() == 1, "invalid mail cursor");
    let next: Cursor = serde_json::from_str(text).map_err(|_| valid())?;
    let prior: Cursor = serde_json::from_value(cursor.clone()).map_err(|_| valid())?;
    ensure!(
        !next.id.trim().is_empty()
            && !next.id.chars().any(char::is_control)
            && (next.received_at, &next.id) > (prior.received_at, &prior.id),
        "invalid mail cursor"
    );
    Ok(json!({"mail":{"received_at":next.received_at,"id":next.id}}))
}

async fn mail_result(
    input: &Value,
    previous: &Value,
    once: bool,
) -> Result<(Option<String>, Option<Value>)> {
    let cmd = Command::new(mail_command()?);
    let mut query = input.clone();
    let cursor = &previous["mail"];
    if !once {
        query["after"] = cursor["received_at"].clone();
        query["after_id"] = cursor["id"].clone();
        ensure!(
            query["after"].is_string() && query["after_id"].is_string(),
            "missing mail cursor"
        );
    }
    let result = tokio::task::spawn_blocking(move || capture(cmd, Some(&query)))
        .await?
        .map_err(capture_error)?;
    let progress = match result.status.code() {
        Some(1) => return Ok((None, None)),
        Some(0) if once => None,
        Some(0) => {
            ensure!(
                !result.capture_incomplete && result.stdout.total <= CHECK_OUTPUT_LIMIT as u64,
                "invalid mail cursor"
            );
            Some(mail_cursor(cursor, &result.stdout.bytes)?)
        }
        _ => bail!("mail check failed"),
    };
    Ok((
        Some("Mail matched the sender, subject and time filters".into()),
        progress,
    ))
}

async fn web_result(
    input: &Value,
    state: &Value,
    previous: &Value,
    repeating: bool,
    fetch: impl AsyncFnOnce(Url) -> Result<Response>,
) -> Result<(Option<String>, Option<Value>, bool)> {
    let web: Web = serde_json::from_value(input.clone())?;
    let url = parse_url(&web.url)?;
    let origin = url.origin().ascii_serialization();
    let page = read_web(fetch(url), &web.expect, repeating)
        .await
        .map_err(|error| match error.downcast::<PageRefused>() {
            Ok(PageRefused(reason)) => unresponsive(&reason).into(),
            Err(error) => error,
        })?;
    let edge = |now: bool, label| match previous.get("matched").and_then(Value::as_bool) {
        Some(before) => (
            (!before && now).then_some(label),
            (now != before).then(|| json!({"matched":now})),
        ),
        None => (now.then_some(label), None),
    };
    let (reason, progress) = match web.expect {
        Expect::Status(_) => edge(web.expect.matched(page.as_ref()), "status matched"),
        Expect::Contains(_) => edge(web.expect.matched(page.as_ref()), "text found"),
        Expect::Changed(true) => {
            let content = page.as_ref().map(|(_, content)| content.as_str());
            let baseline = previous
                .get("baseline")
                .or_else(|| state.get("baseline"))
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing web baseline"))?;
            let changed = content.is_some_and(|content| content != baseline);
            (
                changed.then_some("content changed"),
                changed.then(|| json!({"baseline":content})),
            )
        }
        _ => bail!("invalid web condition"),
    };
    Ok((
        reason
            .zip(page.as_ref())
            .map(|(reason, (status, _))| format!("Web origin {origin} (HTTP {status}): {reason}")),
        progress,
        page.is_some(),
    ))
}

pub(super) async fn evaluate(
    script: &str,
    name: &str,
    state: Value,
    previous: Option<&Value>,
    seq: Option<u64>,
) -> Result<RoutineAction> {
    evaluate_with_fetch(script, name, state, previous, seq, fetch_web).await
}

async fn evaluate_with_fetch(
    script: &str,
    name: &str,
    state: Value,
    previous: Option<&Value>,
    seq: Option<u64>,
    fetch: impl AsyncFnOnce(Url) -> Result<Response>,
) -> Result<RoutineAction> {
    let input = &state["check_input"];
    if script == PROMPT {
        return RoutineAction::validate(json!({"action": "agent", "prompt": prompt_text(input)?}));
    }
    let previous = previous.unwrap_or(&Value::Null);
    let mut quiet = "check_not_met";
    let (matched, mut checkpoint) = match script {
        WEB => {
            let (matched, checkpoint, reached) =
                web_result(input, &state, previous, seq.is_some(), fetch).await?;
            if !reached {
                quiet = WEB_UNREACHABLE;
            }
            (matched, checkpoint)
        }
        BUILD => build::evaluate(input, previous, seq.is_none()).await?,
        MAIL => mail_result(input, previous, seq.is_none()).await?,
        _ => bail!("unknown builtin watch"),
    };
    if let Some(seq) = seq
        && (matched.is_some() || checkpoint.is_some())
    {
        checkpoint.get_or_insert_with(|| json!({}))["seq"] =
            json!(if matched.is_some() { seq } else { seq - 1 });
    }
    let Some(detail) = matched else {
        return RoutineAction::validate(
            json!({"action":"skip","reason":quiet,"checkpoint":checkpoint}),
        );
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
        let quiet = evaluate_with_fetch(WEB, "감시", state.clone(), None, None, page(200, bytes))
            .await
            .unwrap();
        assert!(matches!(quiet, RoutineAction::Skip { .. }));
        let alert = evaluate_with_fetch(WEB, "감시", state, None, None, page(200, "새 소식"))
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

        for (expect, initial_status, match_status) in [
            (json!({"status":201}), 200, 201),
            (json!({"contains":"yes"}), 200, 200),
        ] {
            let state = register_web(
                json!({"url":"https://example.org","expect":expect}),
                false,
                page(initial_status, "no"),
            )
            .await
            .unwrap();
            let mut previous = state["initial_progress"].clone();
            for (status, body, fires) in [
                (match_status, "yes", true),
                (match_status, "yes", false),
                (initial_status, "no", false),
                (match_status, "yes", true),
            ] {
                let seq = super::super::execution_mode::next_sequence(WEB, false, Some(&previous))
                    .unwrap();
                let result = evaluate_with_fetch(
                    WEB,
                    "감시",
                    state.clone(),
                    Some(&previous),
                    seq,
                    page(status, body),
                )
                .await
                .unwrap();
                assert_eq!(result.action_name() == "agent", fires);
                match result {
                    RoutineAction::Agent {
                        checkpoint: Some(p),
                        ..
                    }
                    | RoutineAction::Skip {
                        checkpoint: Some(p),
                        ..
                    } => previous = p,
                    _ => {}
                }
            }
            assert_eq!(previous["seq"], 2);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn repeating_web_watch_treats_an_unreachable_page_as_unmatched() {
        let down = async |_: Url| Err(unresponsive(WEB_OPEN_ERROR).into());
        let silent = async |_: Url| std::future::pending().await;
        for expect in [json!({"status":200}), json!({"contains":"yes"})] {
            let input = json!({"url":"https://example.org","expect":expect});
            let register = register_web(input.clone(), false, silent).await.unwrap();
            assert_eq!(register["initial_progress"]["matched"], false);
            let state = register_web(input, false, down).await.unwrap();
            assert_eq!(state["initial_result"], "지금은 접속되지 않아요.");
            let mut previous = state["initial_progress"].clone();
            for (up, fires) in [
                (false, false),
                (true, true),
                (true, false),
                (false, false),
                (true, true),
            ] {
                let seq = super::super::execution_mode::next_sequence(WEB, false, Some(&previous))
                    .unwrap();
                let (state, previous_value) = (state.clone(), previous.clone());
                let before = Some(&previous_value);
                let result = if up {
                    evaluate_with_fetch(WEB, "감시", state, before, seq, page(200, "yes")).await
                } else {
                    evaluate_with_fetch(WEB, "감시", state, before, seq, down).await
                }
                .unwrap();
                assert_eq!(result.action_name() == "agent", fires);
                if let RoutineAction::Skip { reason, .. } = &result {
                    let shown = reason.as_deref() == Some("지금은 접속되지 않아요.");
                    assert_eq!(shown, !up);
                }
                if let RoutineAction::Agent {
                    checkpoint: Some(p),
                    ..
                }
                | RoutineAction::Skip {
                    checkpoint: Some(p),
                    ..
                } = result
                {
                    previous = p;
                }
            }
            assert_eq!(previous["seq"], 2);
            assert!(
                evaluate_with_fetch(WEB, "감시", state.clone(), None, None, down)
                    .await
                    .is_err()
            );
            let stalled =
                reqwest::Body::wrap_stream(futures::stream::pending::<std::io::Result<Vec<u8>>>());
            if state["check_input"]["expect"]["contains"].is_string() {
                let slow = evaluate_with_fetch(
                    WEB,
                    "감시",
                    state,
                    Some(&previous),
                    Some(3),
                    page(200, stalled),
                );
                assert_eq!(slow.await.unwrap_err().to_string(), WEB_TIMEOUT);
            }
        }
        let changed = json!({"url":"https://example.org","expect":{"changed":true}});
        assert!(register_web(changed, false, down).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_web_watch_is_an_expected_failure() {
        async fn watch(
            url: &str,
            fetch: impl AsyncFnOnce(Url) -> Result<Response>,
        ) -> anyhow::Error {
            let state = json!({"check_input":{"url":url,"expect":{"contains":"x"}}});
            evaluate_with_fetch(WEB, "감시", state, None, None, fetch)
                .await
                .unwrap_err()
        }
        let url = "https://example.org/?key=private-query";
        let missing = "https://missing.invalid/?key=private-query";
        let local = "https://localhost/?key=private-query";
        let stalled =
            reqwest::Body::wrap_stream(futures::stream::pending::<std::io::Result<Vec<u8>>>());
        let cut = reqwest::Body::wrap_stream(futures::stream::iter([Err::<Vec<u8>, _>(
            std::io::Error::other("private-body"),
        )]));
        let too_large = chunks(vec![b'y'; 2 * 1024 * 1024], vec![b'y']);
        for (error, reason) in [
            (
                watch(url, page(403, "private-body")).await,
                "웹 페이지를 열 수 없어요. (HTTP 403)",
            ),
            (
                watch(missing, fetch_web).await,
                "웹 페이지를 열 수 없어요. (주소 이름을 찾지 못함)",
            ),
            (
                watch(url, page(200, cut)).await,
                "웹 페이지를 열 수 없어요. (응답을 읽지 못함)",
            ),
            (
                watch(url, page(200, too_large)).await,
                "웹 페이지를 열 수 없어요. (본문이 2 MiB를 넘음)",
            ),
            (watch(url, page(200, stalled)).await, WEB_TIMEOUT),
            (watch(local, fetch_web).await, WEB_PRIVATE),
        ] {
            assert_eq!(error.to_string(), reason);
            assert!(
                error.downcast_ref::<WakeFailure>().is_some_and(|e| e.1),
                "{reason}"
            );
        }
        let broken = watch("broken", page(200, "x")).await;
        assert!(!broken.is::<WakeFailure>(), "{broken}");
        let input = json!({"url":local,"expect":{"status":200}});
        let refused = register_web(input, false, fetch_web).await.unwrap_err();
        assert_eq!(refused.to_string(), WEB_PRIVATE);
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
        let rejected =
            evaluate_with_fetch(WEB, "감시", state.clone(), None, None, page(200, oversized)).await;
        assert!(rejected.unwrap_err().to_string().contains("2 MiB"));
        let action = evaluate_with_fetch(WEB, "요약해 알리기", state, None, None, page(200, body))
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

        let before = json!({"received_at":"2027-01-01T10:00:00Z","id":"first"});
        let valid = br#"{"received_at":"2027-01-01T11:00:00+01:00","id":"second"}"#;
        let after = mail_cursor(&before, valid).unwrap();
        assert!(mail_cursor(&after["mail"], valid).is_err());
        for invalid in [
            b"".as_slice(),
            br#"{"received_at":"2027-01-01T09:00:00Z","id":"second"}"#,
            br#"{"received_at":"not a date","id":"private-mail-id"}"#,
        ] {
            let error = mail_cursor(&before, invalid).unwrap_err();
            assert_eq!(error.to_string(), "invalid mail cursor");
        }

        let rows = |low: &str, attempt: u64, high: &str| {
            serde_json::from_value::<Vec<build::Run>>(json!([
                {"databaseId":9,"number":9,"headSha":"abcdef1","attempt":1,"status":"completed","conclusion":"success"},
                {"databaseId":10,"number":10,"headSha":"abcdef1","attempt":attempt,"status":low,"conclusion":"success"},
                {"databaseId":11,"number":11,"headSha":"abcdef1","attempt":1,"status":high,"conclusion":"failure"}
            ]))
            .unwrap()
        };
        let (saved, none) = build::progress(&rows("in_progress", 1, "queued"), None, "repo", false)
            .await
            .unwrap();
        assert!(none.is_none());
        let (saved, next) = build::progress(
            &rows("in_progress", 1, "completed"),
            Some(&saved),
            "repo",
            false,
        )
        .await
        .unwrap();
        assert!(next.unwrap().contains("run 11 attempt 1"));
        let (saved, next) = build::progress(
            &rows("completed", 1, "completed"),
            Some(&saved),
            "repo",
            false,
        )
        .await
        .unwrap();
        assert!(next.unwrap().contains("run 10 attempt 1"));
        let (again, next) = build::progress(
            &rows("completed", 1, "completed"),
            Some(&saved),
            "repo",
            false,
        )
        .await
        .unwrap();
        assert_eq!((again, next), (saved.clone(), None));
        let (_, next) = build::progress(
            &rows("completed", 2, "completed"),
            Some(&saved),
            "repo",
            false,
        )
        .await
        .unwrap();
        assert!(next.unwrap().contains("run 10 attempt 2"));

        #[cfg(unix)]
        {
            use crate::config::{TestEnvVarGuard, test_env_lock};
            use std::os::unix::fs::PermissionsExt;
            let _lock = test_env_lock::acquire_shared_test_env_lock();
            let dir = tempfile::tempdir().unwrap();
            let gh = dir.path().join("gh");
            let script = r#"#!/bin/sh
list=all
if [ "$2" = view ]; then
    list=jobs-$3
elif ! echo "$*" | grep -q headSha; then
    exit 1
fi
while [ $# -gt 0 ]; do [ "$1" = --branch ] && list="branch-$2"; shift; done
cat "$(dirname "$0")/$list"
"#;
            std::fs::write(&gh, script).unwrap();
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
            let _path = TestEnvVarGuard::prepend_path_after_shared_test_env_lock(dir.path());
            let all = [
                (1, "main", "failure"),
                (2, "main", "success"),
                (3, "dev", "failure"),
                (4, "main", "failure"),
                (5, "main", "cancelled"),
                (6, "main", "skipped"),
                (7, "main", "timed_out"),
                (8, "main", "startup_failure"),
                (9, "main", "success"),
                (10, "main", "cancelled"),
            ];
            let publish = |count: usize| {
                let list = |branch: Option<&str>| {
                    let runs = all[..count].iter().rev();
                    let runs = runs.filter(|run| branch.is_none_or(|name| name == run.1));
                    let runs = runs.map(|(id, _, conclusion)| {
                        json!({"databaseId":id,"number":100+id,"headSha":"abcdef123456","attempt":1,"status":"completed","conclusion":conclusion})
                    });
                    json!(runs.collect::<Vec<_>>()).to_string()
                };
                std::fs::write(dir.path().join("all"), list(None)).unwrap();
                std::fs::write(dir.path().join("branch-main"), list(Some("main"))).unwrap();
            };
            let input = |extra: Value| {
                let mut input = json!({"repo":"example/project","workflow":"ci.yml"});
                let fields = input.as_object_mut().unwrap();
                fields.extend(extra.as_object().unwrap().clone());
                input
            };
            for (extra, expected) in [
                (json!({}), vec![2, 3, 4, 5, 6, 7, 8, 9, 10]),
                (json!({"branch":"main"}), vec![2, 4, 5, 6, 7, 8, 9, 10]),
                (json!({"failures_only":true}), vec![3, 4, 7, 8, 10]),
                (
                    json!({"branch":"main","failures_only":true}),
                    vec![4, 7, 8, 10],
                ),
            ] {
                let jobs = |id, required: &str| {
                    let data = json!({"jobs":[
                        {"name":"CI required","conclusion":required},
                        {"name":"other","conclusion":"failure"},
                        {"name":"Linux","conclusion":"cancelled"}
                    ]});
                    std::fs::write(dir.path().join(format!("jobs-{id}")), data.to_string())
                        .unwrap();
                };
                jobs(5, "success");
                std::fs::write(dir.path().join("jobs-10"), "").unwrap();
                publish(1);
                let state = prepare(BUILD, Some(input(extra.clone())), true, false).await;
                let state = state.unwrap_or_else(|error| panic!("{extra}: {error}"));
                let state = state.unwrap();
                let mut saved = state["initial_progress"].clone();
                assert_eq!(
                    saved,
                    json!({"workflow":{"floor":1,"seen":["1:1"]},"seq":0}),
                    "{extra}"
                );
                publish(all.len());
                let mut reported = Vec::new();
                for seq in 1..=12 {
                    if seq == 7 {
                        if extra["failures_only"] == true {
                            assert_eq!(reported.len(), expected.len() - 1);
                        }
                        jobs(10, "failure");
                    }
                    let action = evaluate(BUILD, "감시", state.clone(), Some(&saved), Some(seq));
                    let (detection, checkpoint) = match action.await.unwrap() {
                        RoutineAction::Agent {
                            detection,
                            checkpoint,
                            ..
                        } => (detection, checkpoint),
                        RoutineAction::Skip { checkpoint, .. } => (None, checkpoint),
                        other => panic!("{extra}: {other:?}"),
                    };
                    reported.extend(detection);
                    saved = checkpoint.unwrap_or(saved);
                }
                let expected: Vec<_> = expected
                    .into_iter()
                    .map(|id: usize| {
                        let conclusion = all[id - 1].2;
                        let mut detail = format!(
                            "Build example/project run {id} attempt 1 completed: {conclusion}"
                        );
                        if extra["failures_only"] == true {
                            detail.push_str(&format!(" (#{} abcdef1)", 100 + id));
                            if id == 10 {
                                detail.push_str(" · CI required failed · cancelled: Linux");
                            }
                        }
                        detail
                    })
                    .collect();
                assert_eq!(reported, expected, "{extra}");
            }
            for branch in ["", " ", "-main", "ma\nin"] {
                let refused = prepare(BUILD, Some(input(json!({"branch":branch}))), true, false);
                assert_eq!(
                    refused.await.unwrap_err().to_string(),
                    "invalid branch",
                    "{branch:?}"
                );
            }
            for extra in ["branch", "failures_only"] {
                let mut once = json!({"repo":"example/project","run_id":1});
                once[extra] = json!("main");
                assert!(prepare(BUILD, Some(once), true, true).await.is_err());
            }
        }
    }
}
