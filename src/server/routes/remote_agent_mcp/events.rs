use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::{Response, StatusCode, Url};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use adk_runtime::services::remote_agent_mailbox::{
    WakeLease, WakeResult, subscriptions::Subscription,
};

#[derive(Clone, Copy)]
pub(super) enum CallbackFailure {
    Invalid,
    Transport,
    Challenge,
}

impl CallbackFailure {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Invalid => "destination_not_allowed",
            Self::Transport => "timeout_or_transport",
            Self::Challenge => "challenge_failed",
        }
    }
}

pub(super) fn destination(raw: &str, host: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    (raw.len() <= 2_048
        && url.scheme() == "https"
        && matches!(url.host(), Some(url::Host::Domain(domain)) if domain == host)
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, c, ..] = ip.octets();
            !matches!(
                (a, b, c),
                (0 | 10 | 127 | 224..=255, _, _)
                    | (100, 64..=127, _)
                    | (169, 254, _)
                    | (172, 16..=31, _)
                    | (192, 168, _)
                    | (192, 0, 0 | 2)
                    | (192, 88, 99)
                    | (198, 18 | 19, _)
                    | (198, 51, 100)
                    | (203, 0, 113)
            )
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            a & 0xe000 == 0x2000
                && !(a == 0x2001 && (b < 0x0200 || b == 0x0db8))
                && a != 0x2002
                && a & 0xfff0 != 0x3ff0
        }
    }
}

pub(super) fn signing_key(secret: &str) -> Option<Vec<u8>> {
    let key = STANDARD.decode(secret.strip_prefix("whsec_")?).ok()?;
    (24..=64).contains(&key.len()).then_some(key)
}

fn signature(key: &[u8], id: &str, timestamp: i64, body: &[u8]) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    let mut message = ring::hmac::Context::with_key(&key);
    message.update(format!("{id}.{timestamp}.").as_bytes());
    message.update(body);
    format!("v1,{}", STANDARD.encode(message.sign().as_ref()))
}

async fn send(
    subscription: &Subscription,
    host: &str,
    id: &str,
    body: Vec<u8>,
    include_previous: bool,
) -> Result<Response, CallbackFailure> {
    let url = destination(&subscription.url, host).ok_or(CallbackFailure::Invalid)?;
    let key = signing_key(&subscription.secret).ok_or(CallbackFailure::Invalid)?;
    tokio::time::timeout(Duration::from_secs(8), async {
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, 443))
            .await
            .map_err(|_| CallbackFailure::Transport)?
            .take(17)
            .collect();
        if addresses.is_empty()
            || addresses.len() > 16
            || addresses.iter().any(|address| !public(address.ip()))
        {
            return Err(CallbackFailure::Invalid);
        }
        let client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .resolve_to_addrs(host, &addresses)
            .build()
            .map_err(|_| CallbackFailure::Transport)?;
        let timestamp = chrono::Utc::now().timestamp();
        let mut signed = signature(&key, id, timestamp, &body);
        if include_previous
            && timestamp < subscription.rotation_until
            && let Some(previous) = subscription
                .previous_secret
                .as_deref()
                .and_then(signing_key)
        {
            signed.push(' ');
            signed.push_str(&signature(&previous, id, timestamp, &body));
        }
        client
            .post(url)
            .header("content-type", "application/json")
            .header("webhook-id", id)
            .header("webhook-timestamp", timestamp.to_string())
            .header("webhook-signature", signed)
            .header("x-mcp-subscription-id", &subscription.id)
            .body(body)
            .send()
            .await
            .map_err(|_| CallbackFailure::Transport)
    })
    .await
    .map_err(|_| CallbackFailure::Transport)?
}

pub(super) async fn verify(subscription: &Subscription, host: &str) -> Result<(), CallbackFailure> {
    let challenge = Uuid::new_v4().to_string();
    let id = format!("verification_{}", Uuid::new_v4().simple());
    let body = json!({"type": "verification", "challenge": challenge})
        .to_string()
        .into_bytes();
    let mut response = send(subscription, host, &id, body, false).await?;
    if !response.status().is_success() {
        return Err(CallbackFailure::Challenge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| CallbackFailure::Transport)?
    {
        if body.len() + chunk.len() > 4_096 {
            return Err(CallbackFailure::Challenge);
        }
        body.extend_from_slice(&chunk);
    }
    challenge_matches(&body, &challenge)
        .then_some(())
        .ok_or(CallbackFailure::Challenge)
}

fn challenge_matches(body: &[u8], expected: &str) -> bool {
    serde_json::from_slice::<Value>(body).is_ok_and(|received| {
        received
            .get("challenge")
            .and_then(Value::as_str)
            .is_some_and(|value| bool::from(value.as_bytes().ct_eq(expected.as_bytes())))
    })
}

fn wake_envelope(
    request_id: Uuid,
    accepted_at: chrono::DateTime<chrono::Utc>,
) -> (String, Vec<u8>) {
    let id = format!("request_{}", request_id.simple());
    let body = json!({
        "eventId": id,
        "name": super::EVENT,
        "timestamp": accepted_at.to_rfc3339(),
        "data": {"request_id": request_id},
        "cursor": null,
    })
    .to_string()
    .into_bytes();
    (id, body)
}

fn outcome(status: StatusCode) -> WakeResult {
    if status.is_success() {
        WakeResult::Accepted
    } else if status.is_server_error()
        || matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        )
    {
        WakeResult::Retry
    } else {
        WakeResult::Stop
    }
}

pub(crate) async fn wake(lease: &WakeLease, subscription: &Subscription, host: &str) -> WakeResult {
    let (id, body) = wake_envelope(lease.request_id, lease.accepted_at);
    match send(subscription, host, &id, body, true).await {
        Ok(response) => outcome(response.status()),
        Err(CallbackFailure::Transport) => WakeResult::Retry,
        Err(_) => WakeResult::Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callbacks_require_exact_https_host_and_reject_nonpublic_destinations() {
        let host = "callbacks.example";
        assert!(destination("https://callbacks.example/wake", host).is_some());
        for url in [
            "http://callbacks.example/wake",
            "https://callbacks.example.evil.test/wake",
            "https://callbacks.example:8443/wake",
            "https://user@callbacks.example/wake",
            "https://127.0.0.1/wake",
        ] {
            assert!(destination(url, host).is_none(), "{url}");
        }
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "100.64.1.2",
            "169.254.3.4",
            "192.0.2.1",
            "::1",
            "::ffff:127.0.0.1",
            "2001:db8::1",
            "fc00::1",
        ] {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
        assert!(public("93.184.215.14".parse().unwrap()));
    }

    #[test]
    fn verification_requires_this_challenge_in_a_json_string() {
        assert!(challenge_matches(
            br#"{"challenge":"fresh-id"}"#,
            "fresh-id"
        ));
        for body in [
            br#"{"challenge":"old-id"}"#.as_slice(),
            br#"{"challenge":17}"#,
            b"fresh-id",
            b"{}",
        ] {
            assert!(!challenge_matches(body, "fresh-id"));
        }
    }

    #[test]
    fn wake_payload_contains_only_request_id_and_retries_have_one_event_identity() {
        let request = Uuid::from_u128(17);
        let accepted = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let (id, body) = wake_envelope(request, accepted);
        assert_eq!(wake_envelope(request, accepted), (id.clone(), body.clone()));
        let envelope: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            envelope,
            json!({"eventId":id,"name":"request.created","timestamp":accepted.to_rfc3339(),
            "data":{"request_id":request},"cursor":null})
        );
        let key: Vec<u8> = (0..32).collect();
        assert_eq!(
            signature(&key, "test_event", 1_700_000_000, br#"{"fixture":true}"#),
            "v1,zdlFGGK1qsKuoZUrDIokomjHvsZjuTTNR8Md3TNlAdA="
        );
        assert!(matches!(
            outcome(StatusCode::ACCEPTED),
            WakeResult::Accepted
        ));
        assert!(matches!(
            outcome(StatusCode::TOO_MANY_REQUESTS),
            WakeResult::Retry
        ));
        assert!(matches!(
            outcome(StatusCode::SERVICE_UNAVAILABLE),
            WakeResult::Retry
        ));
        for status in [
            StatusCode::GONE,
            StatusCode::PAYLOAD_TOO_LARGE,
            StatusCode::FOUND,
        ] {
            assert!(matches!(outcome(status), WakeResult::Stop), "{status}");
        }
    }
}
