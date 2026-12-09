use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffReason {
    NotInstalled,
    MissingKey,
    GlobalDisabled,
    FeatureDisabled,
    RepositoryDisabled,
    PolicyUnavailable,
}

impl OffReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotInstalled => "not_installed",
            Self::MissingKey => "missing_key",
            Self::GlobalDisabled => "global_disabled",
            Self::FeatureDisabled => "feature_disabled",
            Self::RepositoryDisabled => "repository_disabled",
            Self::PolicyUnavailable => "policy_unavailable",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum DecisionResult {
    Off(OffReason),
    NoAnswer(NoAnswerReason),
    Answer {
        choice: DecisionValue,
        confidence: f64,
        probabilities: BTreeMap<String, f64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAnswerReason {
    InvalidRequest,
    Timeout,
    Transport,
    Authentication,
    Billing,
    RateLimited,
    ProviderError,
    Blocked,
    MissingAnswer,
    InvalidResponse,
    ClientUnavailable,
}

impl NoAnswerReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::Authentication => "authentication",
            Self::Billing => "billing",
            Self::RateLimited => "rate_limited",
            Self::ProviderError => "provider_error",
            Self::Blocked => "blocked",
            Self::MissingAnswer => "missing_answer",
            Self::InvalidResponse => "invalid_response",
            Self::ClientUnavailable => "client_unavailable",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum DecisionValue {
    Noul { answer: bool, p_yes: f64 },
    Choice(String),
    Score(f64),
}

#[derive(Debug, Clone, Copy)]
pub enum Feature {
    Api,
    IssueDuplicate,
    #[cfg(any(test, feature = "test-support"))]
    HostAssignment,
    #[cfg(any(test, feature = "test-support"))]
    RoutinePrecheck,
}

#[derive(Debug, Clone)]
pub struct Scope {
    pub feature: Feature,
    pub repository: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(tag = "format", rename_all = "snake_case")]
pub enum Question {
    #[serde(rename = "bool")]
    Noul {
        #[serde(rename = "question")]
        instructions: String,
        true_description: Option<String>,
        false_description: Option<String>,
    },
    Choice {
        #[serde(rename = "question")]
        instructions: String,
        options: Vec<(String, String)>,
    },
    Score {
        #[serde(rename = "question")]
        instructions: String,
        levels: Vec<String>,
    },
}

pub struct DecisionRequest {
    pub scope: Scope,
    pub template_version: String,
    pub input_text: String,
    pub question: Question,
}

#[derive(Debug, PartialEq)]
pub(crate) struct DecisionObservation {
    pub(crate) template_version: String,
    pub(crate) elapsed_ms: u64,
    pub(crate) input_tokens: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub struct DecisionAttempt {
    pub result: DecisionResult,
    pub(crate) observation: DecisionObservation,
}
