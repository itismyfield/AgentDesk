use super::*;

#[derive(Clone, Debug)]
pub(crate) enum ApiError {
    Status(u16, String),
    RemoteToken,
    Failed(String),
}

impl From<String> for ApiError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Status(_, message) | Self::Failed(message) => message,
            Self::RemoteToken => {
                "non-loopback AGENTDESK_API_URL with configured auth token requires --allow-remote"
            }
        })
    }
}

pub(super) fn request_json(method: &str, path: &str, body: Option<&str>) -> Result<Value, String> {
    request_json_at(&api_base(), method, path, body, Caller::Client).map_err(|e| e.to_string())
}

pub(crate) fn get_json_at(base: &str, path: &str) -> Result<Value, ApiError> {
    request_json_at(base, "GET", path, None, Caller::Client)
}

pub fn cmd_api(
    method: &str,
    path: &str,
    body: Option<&str>,
    agent: Option<&str>,
) -> Result<(), String> {
    let value = request_json_at(&api_base(), method, path, body, Caller::Api(agent))
        .map_err(|e| e.to_string())?;
    print_json(&value);
    Ok(())
}

enum Caller<'a> {
    Client,
    Api(Option<&'a str>),
}

fn request_json_at(
    base: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    caller: Caller<'_>,
) -> Result<Value, ApiError> {
    config::test_instance::environment::validate_api_target(base)?;
    let url = if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    };

    let a = if config::test_instance::requested() {
        config::test_instance::environment::http_agent()
    } else {
        agent()
    };
    let mut req = match method.to_uppercase().as_str() {
        "GET" => a.get(&url),
        "POST" => a.post(&url),
        "PATCH" => a.patch(&url),
        "PUT" => a.put(&url),
        "DELETE" => a.delete(&url),
        other => return Err(format!("Unsupported method: {other}").into()),
    };
    if let Some(token) = auth_token() {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }

    if let Caller::Api(Some(id)) = caller {
        req = req.set("X-Agent-Id", id);
    }
    let method_upper = method.to_ascii_uppercase();
    let resp = if let Some(b) = body {
        req.set("Content-Type", "application/json").send_string(b)
    } else if matches!(method_upper.as_str(), "POST" | "PATCH" | "PUT") {
        req.set("Content-Type", "application/json")
            .send_string("{}")
    } else {
        req.call()
    };

    let resp = match resp {
        Ok(resp) => resp,
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            let message = status_error_message(code, &body);
            if matches!(caller, Caller::Api(_))
                && let Ok(json) = serde_json::from_str::<Value>(&body)
                && let Some(context) = json.get("context")
            {
                return Err(ApiError::Status(code, format!("{message}\n{context}")));
            }
            return Err(ApiError::Status(code, message));
        }
        Err(ureq::Error::Transport(err)) => {
            return Err(connection_error_hint(
                &format!("Request failed: {err}"),
                base,
                "AGENTDESK_API_URL",
            )
            .into());
        }
    };

    if config::test_instance::requested() && (300..400).contains(&resp.status()) {
        return Err("test instance API redirect rejected".to_string().into());
    }
    resp.into_json()
        .map_err(|e| format!("Parse error: {e}").into())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LocalPostError {
    NotLoopback,
    Redirect(u16),
    Transport(String),
    Body(String),
}

pub(crate) const LOCAL_POST_READ: std::time::Duration = std::time::Duration::from_secs(120);

pub(crate) fn post_json_local_at(
    base: &str,
    path: &str,
    body: &Value,
) -> Result<(u16, Value), LocalPostError> {
    post_local(base, path, body, LOCAL_POST_READ)
}

pub(crate) fn post_local(
    base: &str,
    path: &str,
    body: &Value,
    read_timeout: std::time::Duration,
) -> Result<(u16, Value), LocalPostError> {
    post_local_with(base, path, body, read_timeout, None)
}

pub(crate) fn post_local_with(
    base: &str,
    path: &str,
    body: &Value,
    read_timeout: std::time::Duration,
    header: Option<(&str, &str)>,
) -> Result<(u16, Value), LocalPostError> {
    local_request(base, path, Sent::Json(body), read_timeout, header)
}

pub(crate) fn put_local_with(
    base: &str,
    path: &str,
    body: &Value,
    read_timeout: std::time::Duration,
    header: (&str, &str),
) -> Result<(u16, Value), LocalPostError> {
    local_request(base, path, Sent::Put(body), read_timeout, Some(header))
}

pub(crate) fn get_local_with(
    base: &str,
    path: &str,
    read_timeout: std::time::Duration,
    header: (&str, &str),
) -> Result<(u16, Value), LocalPostError> {
    local_request(base, path, Sent::Nothing, read_timeout, Some(header))
}

pub(crate) fn put_local_file(
    base: &str,
    path: &str,
    (file, media): (std::fs::File, &str),
    read_timeout: std::time::Duration,
    header: (&str, &str),
) -> Result<(u16, Value), LocalPostError> {
    local_request(
        base,
        path,
        Sent::File(file, media),
        read_timeout,
        Some(header),
    )
}

enum Sent<'a> {
    Nothing,
    Json(&'a Value),
    Put(&'a Value),
    File(std::fs::File, &'a str),
}

pub(crate) fn post_full(path: &str, body: Value, action: &str) -> Result<(), String> {
    let base = api_base();
    if !url::Url::parse(&format!("{base}{path}")).is_ok_and(|url| {
        url.username().is_empty()
            && url.password().is_none()
            && url.path() == path
            && url.query().is_none()
            && url.fragment().is_none()
    }) {
        return Err("invalid loopback Full server URL".into());
    }
    let failure = |error| match error {
        LocalPostError::NotLoopback => "loopback Full server required",
        LocalPostError::Redirect(_) => "loopback API redirect rejected",
        LocalPostError::Transport(_) | LocalPostError::Body(_) => {
            "Full 서버 응답을 확인할 수 없습니다. 장애 알림은 discord-sendmessage"
        }
    };
    let media = path.ends_with("/force-kill").then_some((
        "Content-Type",
        crate::services::cluster::node_registry::force_kill::CLI_MEDIA,
    ));
    let (status, reply) =
        post_local_with(&base, path, &body, LOCAL_POST_READ, media).map_err(failure)?;
    if !(200..300).contains(&status) {
        if action == "discord-sendcard"
            && let Some(detail) = reply["detail"].as_str()
        {
            return Err(format!("invalid_card: {detail}"));
        }
        if action == "send-to-agent"
            && let Some(line) = crate::domain::agent_handoff::one_line(&reply)
        {
            return Err(line);
        }
        return Err(crate::cli::utils::reply_error(&reply, action, status));
    }
    print_json(&reply);
    Ok(())
}

fn local_request(
    base: &str,
    path: &str,
    body: Sent<'_>,
    read_timeout: std::time::Duration,
    header: Option<(&str, &str)>,
) -> Result<(u16, Value), LocalPostError> {
    config::test_instance::environment::validate_api_target(base)
        .map_err(LocalPostError::Transport)?;
    let url = format!("{base}{path}");
    if !crate::utils::loopback_url::is_loopback_url(&url, None) {
        return Err(LocalPostError::NotLoopback);
    }
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout_connect(std::time::Duration::from_secs(5))
        .timeout_read(read_timeout)
        .build();
    let mut request = match &body {
        Sent::Json(_) => agent.post(&url).set("Content-Type", "application/json"),
        Sent::Put(_) => agent.put(&url).set("Content-Type", "application/json"),
        Sent::File(_, media) => agent.put(&url).set("Content-Type", media),
        Sent::Nothing => agent.get(&url),
    };
    if let Some(token) = auth_token().filter(|token| !token.is_empty()) {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    if let Some((name, value)) = header {
        request = request.set(name, value);
    }
    let sent = match body {
        Sent::Json(body) | Sent::Put(body) => request.send_string(&body.to_string()),
        Sent::File(file, _) => request.send(file),
        Sent::Nothing => request.call(),
    };
    let response = match sent {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(error)) => {
            let hint = format!("Request failed: {error}");
            let hint = connection_error_hint(&hint, base, "AGENTDESK_API_URL");
            return Err(LocalPostError::Transport(hint));
        }
    };
    let status = response.status();
    if (300..400).contains(&status) {
        return Err(LocalPostError::Redirect(status));
    }
    let text = response
        .into_string()
        .map_err(|error| LocalPostError::Body(error.to_string()))?;
    serde_json::from_str(&text)
        .map(|json| (status, json))
        .map_err(|_| LocalPostError::Body(status_error_message(status, &text)))
}
