pub const ROUTINE_SOURCE: &str = "routine-runtime";
pub const OPS_ORIGIN_PREFIX: &str = "workspace_ops:";

pub fn is_routine_input(source: Option<&str>, metadata: Option<&serde_json::Value>) -> bool {
    source == Some(ROUTINE_SOURCE)
        || metadata.is_some_and(|fields| {
            ["routine_id", "routine_run_id", "routine_run_mode"]
                .iter()
                .any(|key| fields.get(*key).is_some())
        })
}

pub fn is_ops_origin(id: &str) -> bool {
    id.strip_prefix(OPS_ORIGIN_PREFIX).is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffMessageKind {
    #[default]
    Request,
    Proposal,
    UserDecision,
    Reply,
}

impl HandoffMessageKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Request => "요청",
            Self::Proposal => "제안",
            Self::UserDecision => "사용자 결정",
            Self::Reply => "회신",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptPolicy {
    #[default]
    NextTurn,
    SameTurn,
}

impl InterruptPolicy {
    const FIELD: &str = "interrupt_policy";

    pub fn place(
        self,
        metadata: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, &'static str> {
        let mut metadata = metadata.unwrap_or_else(|| serde_json::json!({}));
        let fields = metadata.as_object_mut().ok_or("metadata_not_object")?;
        fields.insert(Self::FIELD.into(), serde_json::json!(self));
        Ok(metadata)
    }

    pub fn next_turn_unless_set(
        metadata: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, &'static str> {
        let joins = metadata
            .as_ref()
            .is_some_and(|fields| fields[Self::FIELD] == serde_json::json!(Self::SameTurn));
        let policy = if joins {
            Self::SameTurn
        } else {
            Self::NextTurn
        };
        policy.place(metadata)
    }

    pub fn waits_for_turn(metadata: Option<&serde_json::Value>) -> bool {
        metadata.is_some_and(|fields| fields[Self::FIELD] == serde_json::json!(Self::NextTurn))
    }
}

pub fn one_line(body: &serde_json::Value) -> Option<String> {
    let field = |key: &str| body[key].as_str().unwrap_or("unknown");
    let line = match field("error") {
        "agent not found" => format!("agent not found: {}", field("to_agent_id")),
        "channel unset" => format!("channel unset: {}", field("to_agent_id")),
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
