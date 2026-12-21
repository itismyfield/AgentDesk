mod policy {
    use super::types::{Feature, OffReason, Scope};
    use crate::config::decision_gate::DecisionGateConfig;
    use std::time::Duration;

    pub(super) fn resolve(
        config: &DecisionGateConfig,
        scope: &Scope,
    ) -> Result<Duration, OffReason> {
        if !config.enabled {
            return Err(OffReason::GlobalDisabled);
        }
        let policy = match scope.feature {
            Feature::Api => &config.features.api,
        };
        if !policy.enabled {
            return Err(OffReason::FeatureDisabled);
        }
        Ok(Duration::from_millis(policy.deadline_ms))
    }
}
mod runtime {
    use super::policy;
    use super::types::*;
    use crate::config::decision_gate::DecisionGateConfig;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;
    use tokio::time::Instant;

    mod gemini {
        use super::super::types::{DecisionRequest, DecisionResult, NoAnswerReason};
        use super::{DecisionGate, Ordering, SecretString, parse_response};
        use reqwest::header::HeaderValue;
        use reqwest::{Client, Response, StatusCode};
        use serde_json::Value;
        use std::time::Duration;

        pub(super) const ENDPOINT: &str =
            "https://generativelanguage.googleapis.com/v1beta/decisions";
        const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

        impl DecisionGate {
            pub(super) async fn send(
                &self,
                request: &DecisionRequest,
                body: &Value,
                budget: Duration,
            ) -> Result<DecisionResult, NoAnswerReason> {
                let client = self
                    .client
                    .as_ref()
                    .ok_or(NoAnswerReason::ClientUnavailable)?;
                let mut headers = self.keys.iter().flatten().filter_map(SecretString::header);
                let header = headers.next().ok_or(NoAnswerReason::ClientUnavailable)?;
                self.calls.fetch_add(1, Ordering::Relaxed);
                let data = match (
                    self.fetch(client, header, body, budget).await,
                    headers.next(),
                ) {
                    (
                        Err(
                            NoAnswerReason::Authentication
                            | NoAnswerReason::Billing
                            | NoAnswerReason::RateLimited,
                        ),
                        Some(fallback),
                    ) => self.fetch(client, fallback, body, budget).await?,
                    (result, _) => result?,
                };
                let tokens = data.get("usage").and_then(|usage| {
                    usage
                        .get("total_input_tokens")
                        .and_then(Value::as_u64)
                        .or_else(|| usage.get("totalInputTokens").and_then(Value::as_u64))
                });
                if let Some(tokens) = tokens {
                    self.input_tokens.fetch_add(tokens, Ordering::Relaxed);
                }
                parse_response(&request.question, &data)
            }

            async fn fetch(
                &self,
                client: &Client,
                header: HeaderValue,
                body: &Value,
                budget: Duration,
            ) -> Result<Value, NoAnswerReason> {
                let response = client
                    .post(&self.endpoint)
                    .header("x-goog-api-key", header)
                    .json(body)
                    .timeout(budget)
                    .send()
                    .await
                    .map_err(classify)?;
                match response.status() {
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                        Err(NoAnswerReason::Authentication)
                    }
                    StatusCode::PAYMENT_REQUIRED => Err(NoAnswerReason::Billing),
                    StatusCode::TOO_MANY_REQUESTS => Err(NoAnswerReason::RateLimited),
                    StatusCode::BAD_REQUEST => {
                        let data = read_json(response).await;
                        if data.as_ref().is_ok_and(is_key_error) {
                            Err(NoAnswerReason::Authentication)
                        } else {
                            Err(NoAnswerReason::ProviderError)
                        }
                    }
                    status if status.is_success() => read_json(response).await,
                    _ => Err(NoAnswerReason::ProviderError),
                }
            }
        }

        fn is_key_error(data: &Value) -> bool {
            data["error"]["details"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|detail| detail["reason"].as_str())
                .any(|reason| reason.starts_with("API_KEY_"))
        }

        async fn read_json(mut response: Response) -> Result<Value, NoAnswerReason> {
            if response
                .content_length()
                .is_some_and(|size| size > MAX_RESPONSE_BYTES as u64)
            {
                return Err(NoAnswerReason::InvalidResponse);
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(classify)? {
                if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    return Err(NoAnswerReason::InvalidResponse);
                }
                bytes.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&bytes).map_err(|_| NoAnswerReason::InvalidResponse)
        }

        fn classify(error: reqwest::Error) -> NoAnswerReason {
            if error.is_timeout() {
                NoAnswerReason::Timeout
            } else {
                NoAnswerReason::Transport
            }
        }
    }
    #[path = ""]
    pub(super) mod key {
        use std::fmt;
        use std::process::Stdio;
        use std::time::Duration;
        use tokio::io::AsyncReadExt;
        use tokio::process::Command;
        use tokio_util::sync::CancellationToken;

        pub struct SecretString(String);

        impl SecretString {
            pub(super) fn new(value: String) -> Option<Self> {
                let value = value.trim().to_owned();
                if value.is_empty() {
                    return None;
                }
                crate::utils::redact::register_known_secret(&value);
                Some(Self(value))
            }
            pub(super) fn header(&self) -> Option<reqwest::header::HeaderValue> {
                let mut value = reqwest::header::HeaderValue::from_str(&self.0).ok()?;
                value.set_sensitive(true);
                Some(value)
            }
        }
        impl fmt::Debug for SecretString {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("SecretString([REDACTED])")
            }
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum KeyLookupOutcome {
            On,
            NoKey,
            LookupTimeout,
            AuthFailed,
            Cancelled,
        }
        impl KeyLookupOutcome {
            pub(super) fn boot_label(self) -> &'static str {
                match self {
                    Self::On => "On",
                    Self::NoKey => "Off(no_key)",
                    Self::LookupTimeout => "Off(lookup_timeout)",
                    Self::AuthFailed => "Off(auth_failed)",
                    Self::Cancelled => "Off(cancelled)",
                }
            }
        }

        pub(in crate::services::decision_gate) async fn load(
            captured: Option<SecretString>,
            command: &mut Command,
            reference: &str,
            cancel: &CancellationToken,
        ) -> (Option<SecretString>, KeyLookupOutcome) {
            if captured.is_some() {
                return (captured, KeyLookupOutcome::On);
            }
            command
                .args(["read", reference])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
            let Ok(mut child) = command.spawn() else {
                return (None, KeyLookupOutcome::NoKey);
            };
            let stdout = child.stdout.take().expect("piped stdout");
            let mut bytes = Vec::new();
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(KeyLookupOutcome::Cancelled),
                result = tokio::time::timeout_at(deadline, async {
                    stdout.take(4097).read_to_end(&mut bytes).await?;
                    child.wait().await
                }) => match result {
                    Err(_) => Err(KeyLookupOutcome::LookupTimeout),
                    Ok(Err(_)) => Err(KeyLookupOutcome::AuthFailed),
                    Ok(Ok(status)) if !status.success() => Err(KeyLookupOutcome::AuthFailed),
                    Ok(Ok(_)) => Ok(()),
                }
            };
            if let Err(outcome) = result {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return (None, outcome);
            }
            if bytes.len() > 4096 {
                return (None, KeyLookupOutcome::AuthFailed);
            }
            match String::from_utf8(bytes).ok().and_then(SecretString::new) {
                Some(key) => (Some(key), KeyLookupOutcome::On),
                None => (None, KeyLookupOutcome::NoKey),
            }
        }

        /// # Safety
        /// Call only on the initial single-threaded binary path, before starting children.
        pub unsafe fn capture_initial_keys() -> [Option<SecretString>; 2] {
            unsafe { initial_env::take() }.map(|key| key.and_then(SecretString::new))
        }

        #[cfg(all(test, unix))]
        #[path = "key_tests.rs"]
        mod tests;

        #[path = "key_initial_env.rs"]
        mod initial_env;
    }
    mod parser {
        use super::super::types::{DecisionResult, DecisionValue, NoAnswerReason, Question};
        use serde_json::Value;
        use std::collections::{BTreeMap, BTreeSet};

        pub(in crate::services::decision_gate) fn parse_response(
            question: &Question,
            data: &Value,
        ) -> Result<DecisionResult, NoAnswerReason> {
            let answer = match data.get("answers").and_then(|answers| answers.get("q")) {
                Some(answer) if !answer.is_null() => answer,
                _ if data
                    .get("prompt_feedback")
                    .or_else(|| data.get("promptFeedback"))
                    .is_some_and(|feedback| !feedback.is_null()) =>
                {
                    return Err(NoAnswerReason::Blocked);
                }
                _ => return Err(NoAnswerReason::MissingAnswer),
            };
            let confidence = probability(&answer["confidence"])?;
            let (choice, probabilities) = match question {
                Question::Noul { .. } if answer["type"] == "noul" => {
                    let value = probability(&answer["noul"])?;
                    (
                        DecisionValue::Noul {
                            answer: value >= 0.5,
                            p_yes: value,
                        },
                        BTreeMap::from([("true".into(), value), ("false".into(), 1.0 - value)]),
                    )
                }
                Question::Choice { options, .. } if answer["type"] == "choice" => {
                    let expected = options.iter().map(|(key, _)| key.clone()).collect();
                    let probabilities = distribution(&answer["probabilities"], &expected)?;
                    let selected = answer["choice"]
                        .as_str()
                        .ok_or(NoAnswerReason::InvalidResponse)?;
                    let selected_probability = probabilities
                        .get(selected)
                        .ok_or(NoAnswerReason::InvalidResponse)?;
                    let maximum = probabilities.values().copied().fold(0.0, f64::max);
                    if selected_probability + 1e-9 < maximum {
                        return Err(NoAnswerReason::InvalidResponse);
                    }
                    (DecisionValue::Choice(selected.into()), probabilities)
                }
                Question::Score { levels, .. } if answer["type"] == "score" => {
                    let score = answer["score"]
                        .as_f64()
                        .ok_or(NoAnswerReason::InvalidResponse)?;
                    if !score.is_finite() || !(0.0..=(levels.len() - 1) as f64).contains(&score) {
                        return Err(NoAnswerReason::InvalidResponse);
                    }
                    let expected = (0..levels.len()).map(|i| i.to_string()).collect();
                    (
                        DecisionValue::Score(score),
                        distribution(&answer["probabilities"], &expected)?,
                    )
                }
                _ => return Err(NoAnswerReason::InvalidResponse),
            };
            Ok(DecisionResult::Answer {
                choice,
                confidence,
                probabilities,
            })
        }

        fn probability(value: &Value) -> Result<f64, NoAnswerReason> {
            value
                .as_f64()
                .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
                .ok_or(NoAnswerReason::InvalidResponse)
        }

        fn distribution(
            value: &Value,
            expected: &BTreeSet<String>,
        ) -> Result<BTreeMap<String, f64>, NoAnswerReason> {
            let object = value.as_object().ok_or(NoAnswerReason::InvalidResponse)?;
            if object.keys().cloned().collect::<BTreeSet<_>>() != *expected {
                return Err(NoAnswerReason::InvalidResponse);
            }
            let probabilities: BTreeMap<_, _> = object
                .iter()
                .map(|(key, value)| Ok((key.clone(), probability(value)?)))
                .collect::<Result<_, NoAnswerReason>>()?;
            if !(0.99..=1.01).contains(&probabilities.values().sum::<f64>()) {
                return Err(NoAnswerReason::InvalidResponse);
            }
            Ok(probabilities)
        }
    }
    mod request {
        use super::super::types::{DecisionRequest, NoAnswerReason, Question};
        use serde_json::{Value, json};
        use std::collections::BTreeSet;

        pub(super) fn body(request: &DecisionRequest) -> Result<Value, NoAnswerReason> {
            if request.input_text.trim().is_empty() || request.template_version.trim().is_empty() {
                return Err(NoAnswerReason::InvalidRequest);
            }
            let question = match &request.question {
                Question::Noul {
                    instructions,
                    true_description,
                    false_description,
                } => {
                    let mut criteria = serde_json::Map::new();
                    if let Some(description) = true_description {
                        criteria.insert("true_description".into(), json!(description));
                    }
                    if let Some(description) = false_description {
                        criteria.insert("false_description".into(), json!(description));
                    }
                    let mut question = json!({"type": "noul", "instructions": instructions});
                    if !criteria.is_empty() {
                        question["criteria"] = Value::Object(criteria);
                    }
                    question
                }
                Question::Choice {
                    instructions,
                    options,
                } => {
                    let unique: BTreeSet<_> = options.iter().map(|(key, _)| key).collect();
                    if !(2..=255).contains(&options.len())
                        || unique.len() != options.len()
                        || options.iter().any(|(key, description)| {
                            key.trim().is_empty() || description.trim().is_empty()
                        })
                    {
                        return Err(NoAnswerReason::InvalidRequest);
                    }
                    let criteria: serde_json::Map<_, _> = options
                        .iter()
                        .map(|(key, description)| (key.clone(), json!(description)))
                        .collect();
                    json!({"type": "choice", "instructions": instructions, "criteria": criteria})
                }
                Question::Score {
                    instructions,
                    levels,
                } => {
                    if !(2..=255).contains(&levels.len())
                        || levels.iter().any(|level| level.trim().is_empty())
                    {
                        return Err(NoAnswerReason::InvalidRequest);
                    }
                    json!({"type": "score", "instructions": instructions, "criteria": levels})
                }
            };
            if question["instructions"]
                .as_str()
                .is_none_or(|value| value.trim().is_empty())
            {
                return Err(NoAnswerReason::InvalidRequest);
            }
            Ok(
                json!({"model": "gemini-decision-2", "input": [{"type": "text", "text": request.input_text}], "questions": {"q": question}}),
            )
        }
    }
    pub use key::{KeyLookupOutcome, SecretString};
    pub(super) use parser::parse_response;

    pub(super) type PolicySource = Arc<dyn Fn() -> Option<DecisionGateConfig> + Send + Sync>;
    static INSTALLED: OnceLock<Arc<DecisionGate>> = OnceLock::new();

    pub struct DecisionGate {
        source: PolicySource,
        keys: [Option<SecretString>; 2],
        client: Option<reqwest::Client>,
        endpoint: String,
        calls: AtomicU64,
        input_tokens: AtomicU64,
    }
    impl std::fmt::Debug for DecisionGate {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("DecisionGate")
                .field("keys", &self.keys)
                .finish_non_exhaustive()
        }
    }

    impl DecisionGate {
        pub(super) fn new(source: PolicySource, keys: [Option<SecretString>; 2]) -> Self {
            Self {
                source,
                keys,
                client: reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .connect_timeout(Duration::from_secs(1))
                    .build()
                    .ok(),
                endpoint: gemini::ENDPOINT.into(),
                calls: AtomicU64::new(0),
                input_tokens: AtomicU64::new(0),
            }
        }

        pub fn availability(&self, scope: &Scope) -> Result<Duration, OffReason> {
            self.policy_for(scope)
        }

        #[cfg(any(test, feature = "test-support"))]
        pub fn for_test(
            config: DecisionGateConfig,
            keys: [Option<&str>; 2],
            endpoint: String,
        ) -> Self {
            let mut gate = Self::new(
                Arc::new(move || Some(config.clone())),
                keys.map(|key| key.and_then(|value| SecretString::new(value.into()))),
            );
            gate.endpoint = endpoint;
            gate
        }

        #[cfg(any(test, feature = "test-support"))]
        pub fn install_for_test(self) -> bool {
            install(Arc::new(self), KeyLookupOutcome::On)
        }

        fn policy_for(&self, scope: &Scope) -> Result<Duration, OffReason> {
            if self.keys.iter().all(Option::is_none) {
                return Err(OffReason::MissingKey);
            }
            let config = (self.source)().ok_or(OffReason::PolicyUnavailable)?;
            policy::resolve(&config, scope)
        }

        pub async fn decide(&self, request: &DecisionRequest) -> DecisionAttempt {
            let start = Instant::now();
            let result = self.attempt(request, start).await;
            DecisionAttempt {
                result: result.unwrap_or_else(DecisionResult::NoAnswer),
            }
        }

        async fn attempt(
            &self,
            request: &DecisionRequest,
            start: Instant,
        ) -> Result<DecisionResult, NoAnswerReason> {
            let budget = match self.policy_for(&request.scope) {
                Ok(budget) => budget,
                Err(reason) => return Ok(DecisionResult::Off(reason)),
            };
            let body = request::body(request)?;
            let deadline = start + budget;
            let result = tokio::time::timeout_at(deadline, self.send(request, &body, budget))
                .await
                .map_err(|_| NoAnswerReason::Timeout)?;
            if Instant::now() >= deadline {
                return Err(NoAnswerReason::Timeout);
            }
            if let Err(reason) = self.policy_for(&request.scope) {
                return Ok(DecisionResult::Off(reason));
            }
            result
        }
    }

    pub(super) fn install(gate: Arc<DecisionGate>, outcome: KeyLookupOutcome) -> bool {
        if INSTALLED.set(gate).is_err() {
            return false;
        }
        tracing::info!(outcome = outcome.boot_label(), "Decision gate availability");
        true
    }

    pub fn installed() -> Option<&'static Arc<DecisionGate>> {
        INSTALLED.get()
    }

    pub fn usage() -> serde_json::Value {
        let (calls, input_tokens) = installed().map_or((0, 0), |gate| {
            (
                gate.calls.load(Ordering::Relaxed),
                gate.input_tokens.load(Ordering::Relaxed),
            )
        });
        serde_json::json!({"calls": calls, "input_tokens": input_tokens})
    }

    #[cfg(test)]
    mod tests;
}
mod types {
    use std::collections::BTreeMap;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum OffReason {
        NotInstalled,
        MissingKey,
        GlobalDisabled,
        FeatureDisabled,
        PolicyUnavailable,
    }

    impl OffReason {
        pub fn as_str(self) -> &'static str {
            match self {
                Self::NotInstalled => "not_installed",
                Self::MissingKey => "missing_key",
                Self::GlobalDisabled => "global_disabled",
                Self::FeatureDisabled => "feature_disabled",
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
    }

    #[derive(Debug, Clone)]
    pub struct Scope {
        pub feature: Feature,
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

    pub struct DecisionAttempt {
        pub result: DecisionResult,
    }
}

pub use runtime::key::capture_initial_keys;
pub use runtime::{DecisionGate, KeyLookupOutcome, SecretString, installed, usage};
pub use types::{
    DecisionRequest, DecisionResult, DecisionValue, Feature, NoAnswerReason, OffReason, Question,
    Scope,
};

pub async fn initialize(
    [primary, fallback]: [Option<SecretString>; 2],
    cancel: &tokio_util::sync::CancellationToken,
) -> KeyLookupOutcome {
    use runtime::key::load;
    let mut first = tokio::process::Command::new("agent-op");
    let mut second = tokio::process::Command::new("agent-op");
    let ((primary, outcome), (fallback, fallback_outcome)) = tokio::join!(
        load(
            primary,
            &mut first,
            "op://AgentDesk/Gemini API/credential",
            cancel
        ),
        load(
            fallback,
            &mut second,
            "op://AgentDesk/Gemini API Fallback/credential",
            cancel
        ),
    );
    let outcome = match (outcome, fallback_outcome) {
        (KeyLookupOutcome::Cancelled, _) | (_, KeyLookupOutcome::Cancelled) => {
            KeyLookupOutcome::Cancelled
        }
        (_, KeyLookupOutcome::On) => KeyLookupOutcome::On,
        (outcome, _) => outcome,
    };
    if outcome != KeyLookupOutcome::Cancelled {
        let source = std::sync::Arc::new(|| {
            crate::config::snapshot().map(|config| config.decision_gate.clone())
        });
        runtime::install(
            std::sync::Arc::new(DecisionGate::new(source, [primary, fallback])),
            outcome,
        );
    }
    outcome
}

#[cfg(test)]
mod tests;
