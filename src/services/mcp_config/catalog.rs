use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};

const MCP_PROTOCOL_VERSION: &str = "2025-11-25";

pub(super) fn valid_atom(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"_.:-".contains(&ch))
}

pub(crate) fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| "Cannot initialize MCP discovery client".into())
}

pub(crate) async fn tools(
    client: &reqwest::Client,
    entry: &Value,
) -> Result<BTreeSet<String>, String> {
    tokio::time::timeout(Duration::from_secs(10), discover_tools(client, entry))
        .await
        .map_err(|_| "MCP discovery timed out")?
}

async fn discover_tools(
    client: &reqwest::Client,
    entry: &Value,
) -> Result<BTreeSet<String>, String> {
    let (init, session) = rpc(
        client,
        entry,
        None,
        MCP_PROTOCOL_VERSION,
        "initialize",
        Some(1),
        json!({
            "protocolVersion":MCP_PROTOCOL_VERSION, "capabilities":{},
            "clientInfo":{"name":"agentdesk-provider-sync","version":env!("CARGO_PKG_VERSION")}
        }),
    )
    .await?;
    let version = init["result"]["protocolVersion"]
        .as_str()
        .ok_or("Invalid MCP initialize response")?;
    if ![
        MCP_PROTOCOL_VERSION,
        "2025-06-18",
        "2025-03-26",
        "2024-11-05",
    ]
    .contains(&version)
    {
        return Err("Unsupported MCP protocol version".into());
    }
    rpc(
        client,
        entry,
        session.as_deref(),
        version,
        "notifications/initialized",
        None,
        json!({}),
    )
    .await?;
    let mut tools = BTreeSet::new();
    let mut cursor = None;
    let mut seen = BTreeSet::new();
    for page in 0..32 {
        let params = cursor
            .as_ref()
            .map_or_else(|| json!({}), |cursor| json!({"cursor":cursor}));
        let (value, _) = rpc(
            client,
            entry,
            session.as_deref(),
            version,
            "tools/list",
            Some(page + 2),
            params,
        )
        .await?;
        for tool in value["result"]["tools"]
            .as_array()
            .ok_or("Invalid MCP tools/list response")?
        {
            let name = tool["name"]
                .as_str()
                .filter(|name| valid_atom(name))
                .ok_or("Invalid MCP tool name")?;
            tools.insert(name.to_string());
        }
        match value["result"].get("nextCursor") {
            None | Some(Value::Null) => return Ok(tools),
            Some(Value::String(next)) if !next.is_empty() && seen.insert(next.clone()) => {
                cursor = Some(next.clone())
            }
            _ => return Err("Invalid MCP tools/list cursor".into()),
        }
    }
    Err("MCP tools/list page limit exceeded".into())
}

async fn rpc(
    client: &reqwest::Client,
    entry: &Value,
    session: Option<&str>,
    version: &str,
    method: &str,
    id: Option<u64>,
    params: Value,
) -> Result<(Value, Option<String>), String> {
    let failed = || format!("MCP {method} failed");
    let mut request = client
        .post(entry["serverUrl"].as_str().ok_or_else(failed)?)
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", version);
    if let Some(headers) = entry.get("headers") {
        for (key, value) in headers.as_object().ok_or_else(failed)? {
            request = request.header(key, value.as_str().ok_or_else(failed)?);
        }
    }
    if let Some(session) = session {
        request = request.header("MCP-Session-Id", session);
    }
    let mut body = json!({"jsonrpc":"2.0","method":method,"params":params});
    if let Some(id) = id {
        body["id"] = json!(id);
    }
    let mut response = request.json(&body).send().await.map_err(|_| failed())?;
    if !response.status().is_success() {
        return Err(format!(
            "MCP {method} failed with HTTP {}",
            response.status().as_u16()
        ));
    }
    let session = response
        .headers()
        .get("MCP-Session-Id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let Some(id) = id else {
        return Ok((Value::Null, session));
    };
    let result = |value: Value| {
        if value.get("error").is_some()
            || value.get("result").is_none()
            || value.get("id") != Some(&json!(id))
        {
            return Err(failed());
        }
        Ok((value, session))
    };
    let sse = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"));
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > 1_048_576 {
            return Err(failed());
        }
        if sse {
            let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
            for event in text.split("\n\n").take(text.split("\n\n").count() - 1) {
                let data = event
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect::<Vec<_>>()
                    .join("\n");
                if let Ok(value) = serde_json::from_str::<Value>(&data)
                    && value.get("id") == Some(&json!(id))
                {
                    return result(value);
                }
            }
        }
    }
    if sse {
        return Err(failed());
    }
    result(serde_json::from_slice(&bytes).map_err(|_| failed())?)
}
