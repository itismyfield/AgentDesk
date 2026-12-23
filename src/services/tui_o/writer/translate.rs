use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::json;

use crate::domain::message_split::{DISCORD_MSG_LIMIT, discord_message_units};
use crate::services::tui_o::shadow::THINKING_LABEL;

static CLIENT: LazyLock<reqwest::Result<Client>> = LazyLock::new(|| {
    Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(5))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
});

static WARN: Mutex<Option<(Instant, u64)>> = Mutex::new(None);

pub(super) fn warn_failure(provider: &'static str, reason: &'static str) {
    let mut warning = WARN.lock().unwrap_or_else(|err| err.into_inner());
    if let Some((last, count)) = warning.as_mut()
        && last.elapsed() < Duration::from_secs(300)
    {
        *count = count.saturating_add(1);
        tracing::debug!(reason, "{provider} thinking translation unavailable");
        return;
    }
    let suppressed = warning
        .replace((Instant::now(), 0))
        .map_or(0, |(_, count)| count);
    tracing::warn!(
        reason,
        suppressed,
        "{provider} thinking translation unavailable"
    );
}

type Edit = ((u64, u64), (String, String), u64);

#[derive(Default)]
pub(super) struct Thoughts {
    pub(super) pending: Vec<(crate::services::tui_o::shadow::UnitKey, u32, String)>,
    pub(super) edits: Option<(
        tokio::sync::mpsc::UnboundedSender<Edit>,
        tokio::sync::mpsc::UnboundedReceiver<Edit>,
    )>,
}

pub(super) fn configured_endpoint(raw: Option<String>) -> Option<Url> {
    completion_url(raw.as_deref()?)
}

fn completion_url(value: &str) -> Option<Url> {
    let mut url = Url::parse(value.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    let path = if path.ends_with("/completion") {
        path.to_owned()
    } else {
        format!("{path}/completion")
    };
    url.set_path(&path);
    url.set_fragment(None);
    Some(url)
}

fn split_label(payload: &str) -> (&str, &str) {
    payload
        .strip_prefix(THINKING_LABEL)
        .map_or(("", payload), |rest| (THINKING_LABEL, rest))
}

fn outside_code(text: &str) -> String {
    let mut runs = Vec::new();
    for (index, _) in text.match_indices('`') {
        if let Some((_, end)) = runs.last_mut()
            && *end == index
        {
            *end += 1;
        } else {
            runs.push((index, index + 1));
        }
    }
    let mut plain = String::with_capacity(text.len());
    let (mut copied, mut next) = (0, 0);
    while let Some(&(start, end)) = runs.get(next) {
        let width = end - start;
        next += 1;
        if let Some(close) = runs[next..]
            .iter()
            .position(|&(open, close)| close - open == width)
        {
            plain.push_str(&text[copied..start]);
            next += close + 1;
            copied = runs[next - 1].1;
        }
    }
    plain.push_str(&text[copied..]);
    plain
}

fn language_counts(body: &str) -> (usize, usize) {
    let plain = outside_code(body);
    let visible = if plain.trim().is_empty() {
        body
    } else {
        &plain
    };
    visible.chars().fold((0, 0), |(hangul, latin), c| {
        (
            hangul + usize::from(matches!(c, '\u{AC00}'..='\u{D7A3}')),
            latin + usize::from(c.is_ascii_alphabetic()),
        )
    })
}

fn hanja(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{323AF}')
}

pub(super) fn needs_translation(source: &str) -> bool {
    let (_, body) = split_label(source);
    let (hangul, latin) = language_counts(body);
    latin >= 12 && hangul * 100 < (hangul + latin) * 20
}

fn validate_translation(source: &str, translation: &str) -> Option<String> {
    let (label, body) = split_label(source);
    let body = body.trim();
    let translation = translation.trim();
    if translation.is_empty()
        || translation == body
        || translation.contains("<start_of_turn>")
        || translation.contains("<end_of_turn>")
        || translation
            .chars()
            .filter(|c| hanja(*c))
            .any(|c| !body.contains(c))
    {
        return None;
    }

    let (hangul, latin) = language_counts(translation);
    let source_chars = body.chars().count();
    let translated_chars = translation.chars().count();
    if hangul < 4
        || hangul * 100 < (hangul + latin) * 30
        || translated_chars * 10 < source_chars
        || translated_chars > source_chars * 3 + 40
        || discord_message_units(label) + discord_message_units(translation) > DISCORD_MSG_LIMIT
    {
        return None;
    }
    Some(format!("{label}{translation}"))
}

#[derive(Deserialize)]
struct Completion {
    content: String,
    stopped_limit: Option<bool>,
}

async fn complete(endpoint: Url, source: &str) -> Result<Completion, &'static str> {
    let client = CLIENT.as_ref().map_err(|_| "client")?;
    let (_, body) = split_label(source);
    let prompt = format!(
        "<start_of_turn>user\nYou are a professional English (en) to Korean (ko) translator. Your goal is to accurately convey the meaning and nuances of the original English text while adhering to Korean grammar, vocabulary, and cultural sensitivities.\nProduce only the Korean translation, without any additional explanations or commentary. Please translate the following English text into Korean:\n\n\n{body}<end_of_turn>\n<start_of_turn>model\n",
    );
    let mut response = client
        .post(endpoint)
        .json(&json!({
            "prompt": prompt,
            "temperature": 0.0,
            "n_predict": 2048,
            "stop": ["<end_of_turn>", "<eos>"],
            "cache_prompt": true
        }))
        .send()
        .await
        .map_err(|err| {
            if err.is_timeout() {
                "timeout"
            } else {
                "request"
            }
        })?;
    if !response.status().is_success() {
        return Err("status");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "body")? {
        if bytes.len().saturating_add(chunk.len()) > 128 * 1024 {
            return Err("oversize body");
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "invalid response")
}

pub(super) async fn translate_thought(
    provider: &'static str,
    endpoint: Url,
    source: &str,
) -> Option<String> {
    let completion = match complete(endpoint, source).await {
        Ok(completion) => completion,
        Err(reason) => {
            warn_failure(provider, reason);
            return None;
        }
    };
    *WARN.lock().unwrap_or_else(|err| err.into_inner()) = None;
    if completion.stopped_limit == Some(true) {
        return None;
    }
    let text = completion.content.trim();
    let text = text.strip_suffix("<end_of_turn>").unwrap_or(text);
    validate_translation(source, text)
}

#[cfg(test)]
pub(super) mod tests {
    use axum::http::StatusCode;
    use axum::response::Redirect;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::{Value, json};

    use super::*;

    const SOURCE: &str = "I need to read the current state and then check the pending card.";
    const KOREAN: &str = "현재 상태를 읽고 대기 중인 카드를 확인해야 한다.";

    #[test]
    fn korean_majority_thought_skips_translation_request() {
        let payload = format!(
            "{THINKING_LABEL}현재 준비 상태를 확인한다. `excessively_long_ascii_identifier`\n```rust\nlet overly_verbose_ascii_variable = construct_a_large_value();\n```"
        );
        assert!(!needs_translation(&payload));
        assert!(needs_translation(&format!("{THINKING_LABEL}{SOURCE}")));
        assert!(!needs_translation("Short idea"));
        assert!(!needs_translation("가나 abcdefghijkl 가마"));
        assert!(needs_translation("가나다 abcdefghijklmn"));
    }

    #[test]
    fn translation_with_hanja_or_invalid_shape_is_rejected() {
        let source = format!("{THINKING_LABEL}{SOURCE}");
        assert_eq!(
            validate_translation(&source, KOREAN),
            Some(format!("{THINKING_LABEL}{KOREAN}"))
        );
        for invalid in [
            "",
            SOURCE,
            "현재 좀비(殭屍)를 비롯한 여러 상태를 대조한다.",
            "현재 상태를\u{20000} 정확하게 확인한다.",
            "현재 <start_of_turn>상태를 먼저 비교한다.",
            "현재 상태를 <end_of_turn> 비교해야 한다.",
            "Only a few Korean syllables here 상태",
            "가나다라",
            &"현재 상태 확인 ".repeat(100),
        ] {
            assert!(
                validate_translation(&source, invalid).is_none(),
                "{invalid}"
            );
        }
        assert!(
            validate_translation(
                &"State verification ".repeat(95),
                &"😀 상태 확인".repeat(285)
            )
            .is_none()
        );
        assert!(
            validate_translation(
                &format!("Checking all pending state around 漢. {SOURCE}"),
                "기호 漢 그리고 대기 상태를 확인한다."
            )
            .is_some()
        );
    }

    #[tokio::test]
    async fn translate_gemma_wire_accepts_only_valid_non_redirected_completion() {
        let app = Router::new()
            .route(
                "/custom/completion",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["temperature"], 0.0);
                    assert_eq!(body["n_predict"], 2048);
                    assert_eq!(body["cache_prompt"], true);
                    assert_eq!(body["stop"], json!(["<end_of_turn>", "<eos>"]));
                    let prompt = body["prompt"].as_str().unwrap();
                    assert!(prompt.starts_with("<start_of_turn>user\nYou are a professional English (en) to Korean (ko) translator."));
                    assert!(prompt.ends_with(&format!("\n\n\n{SOURCE}<end_of_turn>\n<start_of_turn>model\n")));
                    assert!(!prompt.contains(THINKING_LABEL));
                    Json(json!({"content": format!(" {KOREAN}<end_of_turn> ")}))
                }),
            )
            .route("/redirect/completion", post(|| async { Redirect::temporary("/custom/completion") }))
            .route("/offline/completion", post(|| async { StatusCode::SERVICE_UNAVAILABLE }))
            .route("/malformed/completion", post(|| async { "not json" }))
            .route("/truncated/completion", post(|| async { Json(json!({"content": KOREAN, "stopped_limit": true})) }))
            .route("/hanja/completion", post(|| async { Json(json!({"content": format!("漢 {KOREAN}")})) }));
        let (url, server) = serve(app).await;
        let source = format!("{THINKING_LABEL}{SOURCE}");
        let endpoint = completion_url(&format!("{url}/custom/completion/")).unwrap();
        assert_eq!(
            translate_thought("agy", endpoint, &source).await,
            Some(format!("{THINKING_LABEL}{KOREAN}"))
        );
        for path in ["redirect", "offline", "malformed", "truncated", "hanja"] {
            let endpoint = completion_url(&format!("{url}/{path}")).unwrap();
            assert_eq!(
                translate_thought("agy", endpoint, &source).await,
                None,
                "{path}"
            );
        }
        assert!(completion_url("file:///translation").is_none());
        server.abort();
    }

    pub(crate) async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, server)
    }
}
