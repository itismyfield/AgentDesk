use super::super::types::{DecisionRequest, DecisionResult, NoAnswerReason};
use super::{DecisionGate, Ordering, SecretString, parse_response};
use reqwest::header::HeaderValue;
use reqwest::{Client, Response, StatusCode};
use serde_json::Value;
use std::time::Duration;

pub(super) const ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/decisions";
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

impl DecisionGate {
    pub(super) async fn send(
        &self,
        request: &DecisionRequest,
        body: &Value,
        budget: Duration,
    ) -> Result<(DecisionResult, Option<u64>), NoAnswerReason> {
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
        Ok((parse_response(&request.question, &data)?, tokens))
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
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(NoAnswerReason::Authentication),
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
