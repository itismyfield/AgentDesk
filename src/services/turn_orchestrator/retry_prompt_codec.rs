use serde::{Deserialize, Serialize};

const PREFIX: &str = "\u{1e}agentdesk.retry-prompt.v1\n";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preludes {
    pub recovery: Option<String>,
    pub feedback: Option<String>,
    pub wip: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPromptContext {
    version: u8,
    legacy_rendered: bool,
    pub raw: Option<String>,
    pub selected: Preludes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    routed_live: bool,
}

impl RetryPromptContext {
    pub fn raw(raw: Option<String>) -> Self {
        Self {
            version: 1,
            legacy_rendered: false,
            raw,
            selected: Preludes::default(),
            expected_prompt: None,
            routed_live: false,
        }
    }

    pub fn for_routing(reply: Option<String>, queued: bool) -> Option<String> {
        let mut context = if queued {
            Self::restore(reply)
        } else {
            Self::raw(reply)
        };
        context.routed_live = !queued;
        context.requeue()
    }

    pub fn is_routed_live(value: Option<&str>) -> bool {
        Self::decode(value).is_some_and(|context| context.routed_live)
    }

    pub fn restore(value: Option<String>) -> Self {
        if value.is_none() {
            return Self::raw(None);
        }
        Self::decode(value.as_deref()).unwrap_or(Self {
            legacy_rendered: true,
            ..Self::raw(value)
        })
    }

    pub fn decode(value: Option<&str>) -> Option<Self> {
        let context: Self = serde_json::from_str(value?.strip_prefix(PREFIX)?).ok()?;
        (context.version == 1).then_some(context)
    }

    pub fn encode(&self) -> Option<String> {
        serde_json::to_string(self)
            .ok()
            .map(|json| format!("{PREFIX}{json}"))
    }

    pub fn may_select(&self) -> bool {
        !self.legacy_rendered
    }

    pub fn requeue(&self) -> Option<String> {
        // Selection only borrows the channel stash until confirmed input; handback consumes nothing.
        Self {
            selected: Preludes::default(),
            expected_prompt: None,
            ..self.clone()
        }
        .encode()
    }
}
