mod policy;
mod runtime {
    use super::policy;
    use super::types::*;
    use crate::config::decision_gate::DecisionGateConfig;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};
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
                status: &mut Option<u16>,
            ) -> Result<(DecisionResult, Option<u64>), NoAnswerReason> {
                let client = self
                    .client
                    .as_ref()
                    .ok_or(NoAnswerReason::ClientUnavailable)?;
                let mut headers = self.keys.iter().flatten().filter_map(SecretString::header);
                let header = headers.next().ok_or(NoAnswerReason::ClientUnavailable)?;
                self.calls.fetch_add(1, Ordering::Relaxed);
                let primary = self.fetch(client, header, body, budget, status).await;
                let data = match (primary, headers.next()) {
                    (
                        Err(
                            NoAnswerReason::Authentication
                            | NoAnswerReason::Billing
                            | NoAnswerReason::RateLimited,
                        ),
                        Some(fallback),
                    ) => self.fetch(client, fallback, body, budget, status).await?,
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
                Ok((parse_response(&request.question, &data)?, tokens))
            }

            async fn fetch(
                &self,
                client: &Client,
                header: HeaderValue,
                body: &Value,
                budget: Duration,
                status: &mut Option<u16>,
            ) -> Result<Value, NoAnswerReason> {
                *status = None;
                let response = client
                    .post(&self.endpoint)
                    .header("x-goog-api-key", header)
                    .json(body)
                    .timeout(budget)
                    .send()
                    .await
                    .map_err(classify)?;
                *status = Some(response.status().as_u16());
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
    pub(super) mod key;
    mod parser;
    mod request;
    pub use key::{KeyLookupOutcome, SecretString};
    pub(super) use parser::parse_response;

    pub(super) type PolicySource = Arc<dyn Fn() -> Option<DecisionGateConfig> + Send + Sync>;
    static INSTALLED: OnceLock<Arc<DecisionGate>> = OnceLock::new();

    type Refusal = (&'static str, &'static str);

    pub struct DecisionGate {
        refusals: Mutex<VecDeque<([u8; 32], Refusal)>>,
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
                refusals: Mutex::default(),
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

        pub fn cached_refusal(&self, hash: [u8; 32]) -> Option<Refusal> {
            let recent = self.refusals.lock().unwrap_or_else(PoisonError::into_inner);
            recent
                .iter()
                .find_map(|(key, reason)| (*key == hash).then_some(*reason))
        }

        pub fn remember_refusal(&self, hash: [u8; 32], refusal: Refusal) {
            let mut recent = self.refusals.lock().unwrap_or_else(PoisonError::into_inner);
            recent.truncate(1023);
            recent.push_front((hash, refusal));
        }

        pub fn availability(&self, scope: &Scope) -> Result<Duration, OffReason> {
            if self.keys.iter().all(Option::is_none) {
                return Err(OffReason::MissingKey);
            }
            let config = (self.source)().ok_or(OffReason::PolicyUnavailable)?;
            policy::resolve(&config, scope)
        }

        pub async fn decide(&self, request: &DecisionRequest) -> DecisionAttempt {
            self.decide_with_status(request, &mut None).await
        }

        pub async fn decide_with_status(
            &self,
            request: &DecisionRequest,
            status: &mut Option<u16>,
        ) -> DecisionAttempt {
            *status = None;
            let start = Instant::now();
            let result = self
                .attempt(request, start, status)
                .await
                .unwrap_or_else(|reason| (DecisionResult::NoAnswer(reason), None));
            DecisionAttempt {
                result: result.0,
                observation: DecisionObservation {
                    template_version: request.template_version.clone(),
                    elapsed_ms: start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                    input_tokens: result.1,
                },
            }
        }

        async fn attempt(
            &self,
            request: &DecisionRequest,
            start: Instant,
            status: &mut Option<u16>,
        ) -> Result<(DecisionResult, Option<u64>), NoAnswerReason> {
            let budget = match self.availability(&request.scope) {
                Ok(budget) => budget,
                Err(reason) => return Ok((DecisionResult::Off(reason), None)),
            };
            let body = request::body(request)?;
            let deadline = start + budget;
            let result =
                tokio::time::timeout_at(deadline, self.send(request, &body, budget, status))
                    .await
                    .map_err(|_| NoAnswerReason::Timeout)?;
            if Instant::now() >= deadline {
                return Err(NoAnswerReason::Timeout);
            }
            if let Err(reason) = self.availability(&request.scope) {
                return Ok((DecisionResult::Off(reason), None));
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

    #[cfg(all(feature = "fake-e2e", debug_assertions, target_os = "linux"))]
    pub fn install_fake_discord_gate(enabled: bool) -> Result<(), &'static str> {
        let origin = adk_runtime::services::discord_http::discord_proxy_origin()?
            .ok_or("fake decision requires Discord loopback")?;
        let source =
            Arc::new(|| crate::config::snapshot().map(|config| config.decision_gate.clone()));
        let key = enabled
            .then(|| SecretString::new("fake-decision-fixture".into()))
            .flatten();
        let mut gate = DecisionGate::new(source, [key, None]);
        gate.endpoint = format!("{origin}/api/v10/decision-fixture");
        gate.client = Some(
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(1))
                .build()
                .map_err(|_| "fake decision client unavailable")?,
        );
        let outcome = if enabled {
            KeyLookupOutcome::On
        } else {
            KeyLookupOutcome::NoKey
        };
        if !install(Arc::new(gate), outcome) {
            return Err("fake decision already installed");
        }
        Ok(())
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
mod types;

#[cfg(all(feature = "fake-e2e", debug_assertions, target_os = "linux"))]
pub use runtime::install_fake_discord_gate;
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
