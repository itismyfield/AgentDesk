enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum AgentHandoffChannelKind {
        Cc => "cc",
        Cdx => "cdx",
    }
    pub fn as_str(self) -> &'static str
);

impl AgentHandoffChannelKind {
    pub fn parse(value: Option<&str>) -> Result<Self, &'static str> {
        match value.map(str::trim).filter(|value| !value.is_empty()) {
            None | Some("cc") => Ok(Self::Cc),
            Some("cdx") => Ok(Self::Cdx),
            Some(_) => Err("channel_kind must be cc or cdx"),
        }
    }
}

pub fn one_line(body: &serde_json::Value) -> Option<String> {
    let field = |key: &str| body[key].as_str().unwrap_or("unknown");
    let line = match field("error") {
        "agent not found" => format!("agent not found: {}", field("to_agent_id")),
        "channel_kind unset" => {
            let available = body["available_kinds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(",");
            format!(
                "channel_kind unset: {}; available_kinds=[{available}]",
                field("channel_kind")
            )
        }
        "Discord send failed" => {
            let detail = body["detail"].as_str()?.split('{').next()?.trim();
            if detail.is_empty() {
                return None;
            }
            format!("Discord send failed: {detail}")
        }
        _ => return None,
    };
    Some(crate::utils::redact::redact_known_secrets(&line).replace(char::is_control, " "))
}
