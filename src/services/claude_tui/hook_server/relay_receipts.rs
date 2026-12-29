use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

pub const RELAY_REQUEST_ID_HEADER: &str = "x-agentdesk-relay-request-id";
pub const RELAY_PUBLISHED_AT_HEADER: &str = "x-agentdesk-relay-published-at";
pub const RELAY_DEADLINE_HEADER: &str = "x-agentdesk-relay-deadline";
pub const RELAY_RESPOND_BY_HEADER: &str = "x-agentdesk-relay-respond-by";
pub(crate) const DELIVERY_TTL: Duration = Duration::from_secs(60 * 60);
pub(crate) const LEDGER_RETENTION: Duration = Duration::from_secs(2 * 60 * 60);

pub(crate) const QUESTION: &str = "x-agentdesk-permission-id";
pub(crate) const LIFETIME: u64 = 86390;

pub(crate) fn decision(allow: bool) -> Value {
    let behavior = if allow { "allow" } else { "deny" };
    json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":behavior}}})
}

pub(crate) struct Permission {
    pub id: String,
    pub started: DateTime<Utc>,
    proof: Option<([u8; 32], String)>,
}

impl Permission {
    pub fn identity(wire: &str, session: &str, binding: &str, payload: &Value) -> String {
        let bytes = serde_json::to_vec(&(wire, session, binding, payload)).expect("JSON payload");
        format!("hook-v1/{}", blake3::hash(&bytes))
    }

    pub fn receive(
        headers: &HeaderMap,
        published: DateTime<Utc>,
        ctx: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
        session: &str,
        payload: &Value,
    ) -> Option<Self> {
        use crate::services::platform::private_file::open_private;
        use crate::services::tui_prompt_dedupe::binding_context::{BINDING_HEADER, context_path};
        use std::io::Read;
        let get = |name: &str| headers.get(name)?.to_str().ok();
        let attempt = get(RELAY_REQUEST_ID_HEADER)?.to_owned();
        let Some(header) = headers.get(QUESTION) else {
            return Some(Self {
                started: published,
                id: uuid::Uuid::new_v4().to_string(),
                proof: None,
            });
        };
        let wire = header.to_str().ok()?;
        let (uuid, at) = wire.split_once('/')?;
        let uuid = uuid::Uuid::parse_str(uuid).ok()?;
        let started = at.parse::<DateTime<Utc>>().ok()?;
        if started < ctx.created_at
            || started > published
            || Utc::now() - started > chrono::Duration::seconds(LIFETIME as i64)
        {
            return None;
        }
        let path = context_path("claude", &ctx.execution_nonce)
            .ok()?
            .with_extension(format!("{uuid}.key"));
        let mut key = [0; 32];
        open_private(&path).ok()?.read_exact(&mut key).ok()?;
        Some(Self {
            started,
            id: Self::identity(wire, session, get(BINDING_HEADER)?, payload),
            proof: Some((key, attempt)),
        })
    }

    pub fn reply(&self, allow: bool) -> Value {
        match &self.proof {
            None => decision(allow),
            Some((key, attempt)) => Value::String(proof(key, &self.id, attempt, allow).to_string()),
        }
    }
}

pub(crate) fn proof(key: &[u8; 32], id: &str, attempt: &str, allow: bool) -> blake3::Hash {
    blake3::keyed_hash(key, format!("{id}:{attempt}:{allow}").as_bytes())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RelayReceiptPin {
    provider: String,
    event: String,
    command_session_id: Option<String>,
    payload_hash: String,
    published_at: Option<String>,
    deadline: Option<String>,
    respond_by: Option<String>,
}

impl RelayReceiptPin {
    pub(crate) fn new(
        provider: &str,
        event: &str,
        command_session_id: Option<&str>,
        payload: &Value,
        headers: &HeaderMap,
    ) -> Self {
        let encoded = serde_json::to_vec(payload).unwrap_or_default();
        Self {
            provider: provider.to_string(),
            event: event.to_string(),
            command_session_id: command_session_id.map(str::to_string),
            payload_hash: blake3::hash(&encoded).to_hex().to_string(),
            published_at: header_string(headers, RELAY_PUBLISHED_AT_HEADER),
            deadline: header_string(headers, RELAY_DEADLINE_HEADER),
            respond_by: header_string(headers, RELAY_RESPOND_BY_HEADER),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RelayReceiptTicket {
    request_id: String,
    pin: RelayReceiptPin,
}

#[derive(Clone, Debug)]
pub(crate) struct RelayReceiptResponse {
    pub(crate) status: StatusCode,
    pub(crate) body: Value,
}

#[derive(Clone, Debug)]
pub(crate) enum RelayReceiptBegin {
    Legacy,
    Fresh(RelayReceiptTicket),
    Respond(RelayReceiptResponse),
}

struct RelayReceiptEntry {
    pin: RelayReceiptPin,
    response: Option<RelayReceiptResponse>,
    updated_at: DateTime<Utc>,
}

#[derive(Clone, Default)]
pub(crate) struct RelayReceiptLedger {
    entries: Arc<Mutex<BTreeMap<String, RelayReceiptEntry>>>,
}

impl RelayReceiptLedger {
    pub(crate) fn begin(
        &self,
        headers: &HeaderMap,
        pin: RelayReceiptPin,
        now: DateTime<Utc>,
    ) -> RelayReceiptBegin {
        let Some(raw_request_id) = header_string(headers, RELAY_REQUEST_ID_HEADER) else {
            if freshness_headers_present(headers) {
                return RelayReceiptBegin::Respond(error_response(
                    StatusCode::BAD_REQUEST,
                    "relay freshness headers require a request id",
                ));
            }
            return RelayReceiptBegin::Legacy;
        };
        let request_id = match uuid::Uuid::parse_str(&raw_request_id) {
            Ok(request_id) => request_id.to_string(),
            Err(_) => {
                return RelayReceiptBegin::Respond(error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid relay request id",
                ));
            }
        };

        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        prune_entries(&mut entries, now);
        if let Some(existing) = entries.get(&request_id) {
            if existing.pin != pin {
                return RelayReceiptBegin::Respond(error_response(
                    StatusCode::CONFLICT,
                    "relay request id was reused with different routing inputs or payload",
                ));
            }
            return RelayReceiptBegin::Respond(existing.response.clone().unwrap_or_else(|| {
                validate_freshness(headers, now).err().unwrap_or_else(|| {
                    error_response(StatusCode::TOO_EARLY, "relay request is already in flight")
                })
            }));
        }

        if !freshness_headers_present(headers) {
            return RelayReceiptBegin::Respond(error_response(
                StatusCode::BAD_REQUEST,
                "managed relay requests require published-at and deadline headers",
            ));
        }
        if let Err(response) = validate_freshness(headers, now) {
            return RelayReceiptBegin::Respond(response);
        }

        entries.insert(
            request_id.clone(),
            RelayReceiptEntry {
                pin: pin.clone(),
                response: None,
                updated_at: now,
            },
        );
        let ticket = RelayReceiptTicket { request_id, pin };
        RelayReceiptBegin::Fresh(ticket)
    }

    pub(crate) fn finish_accepted(
        &self,
        ticket: RelayReceiptTicket,
        status: StatusCode,
        body: Value,
    ) {
        self.finish(ticket, status, body);
    }

    pub(crate) fn finish_failed(
        &self,
        ticket: RelayReceiptTicket,
        status: StatusCode,
        body: Value,
    ) {
        self.finish(ticket, status, body);
    }

    pub(crate) fn abandon(&self, ticket: RelayReceiptTicket) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get(&ticket.request_id)
            && entry.response.is_none()
            && entry.pin == ticket.pin
        {
            entries.remove(&ticket.request_id);
        }
    }

    fn finish(&self, ticket: RelayReceiptTicket, status: StatusCode, body: Value) {
        let entry = RelayReceiptEntry {
            pin: ticket.pin,
            response: Some(RelayReceiptResponse { status, body }),
            updated_at: Utc::now(),
        };
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(ticket.request_id, entry);
    }
}

fn header_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn freshness_headers_present(headers: &HeaderMap) -> bool {
    headers.contains_key(RELAY_PUBLISHED_AT_HEADER) || headers.contains_key(RELAY_DEADLINE_HEADER)
}

fn validate_freshness(headers: &HeaderMap, now: DateTime<Utc>) -> Result<(), RelayReceiptResponse> {
    let published = header_string(headers, RELAY_PUBLISHED_AT_HEADER);
    let deadline = header_string(headers, RELAY_DEADLINE_HEADER);
    let (Some(published), Some(deadline)) = (published, deadline) else {
        if freshness_headers_present(headers) {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "relay published-at and deadline headers must be supplied together",
            ));
        }
        return Ok(());
    };
    let published = DateTime::parse_from_rfc3339(&published)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|_| error_response(StatusCode::BAD_REQUEST, "invalid relay published-at"))?;
    let deadline = DateTime::parse_from_rfc3339(&deadline)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|_| error_response(StatusCode::BAD_REQUEST, "invalid relay deadline"))?;
    let max_ttl = chrono::Duration::from_std(DELIVERY_TTL).expect("delivery TTL fits chrono");
    if deadline < published || deadline - published > max_ttl {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "relay deadline exceeds the delivery TTL contract",
        ));
    }
    if let Some(respond_by) = header_string(headers, RELAY_RESPOND_BY_HEADER) {
        let respond_by = DateTime::parse_from_rfc3339(&respond_by)
            .map(|value| value.with_timezone(&Utc))
            .map_err(|_| error_response(StatusCode::BAD_REQUEST, "invalid relay respond-by"))?;
        if respond_by < published || respond_by > deadline {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "relay respond-by lies outside the delivery window",
            ));
        }
    }
    if deadline <= now {
        return Err(error_response(
            StatusCode::GONE,
            "relay delivery deadline expired",
        ));
    }
    Ok(())
}

pub(crate) fn reply_deadline(headers: &HeaderMap) -> Option<DateTime<Utc>> {
    header_string(headers, RELAY_RESPOND_BY_HEADER)?
        .parse()
        .ok()
}

fn prune_entries(entries: &mut BTreeMap<String, RelayReceiptEntry>, now: DateTime<Utc>) {
    let retention = chrono::Duration::from_std(LEDGER_RETENTION).expect("retention fits chrono");
    entries.retain(|_, entry| now - entry.updated_at <= retention);
}

fn error_response(status: StatusCode, error: &str) -> RelayReceiptResponse {
    RelayReceiptResponse {
        status,
        body: json!({"ok": false, "error": error}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn managed_headers(now: DateTime<Utc>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            RELAY_REQUEST_ID_HEADER,
            uuid::Uuid::new_v4().to_string().parse().unwrap(),
        );
        headers.insert(RELAY_PUBLISHED_AT_HEADER, now.to_rfc3339().parse().unwrap());
        headers.insert(
            RELAY_DEADLINE_HEADER,
            (now + chrono::Duration::minutes(30))
                .to_rfc3339()
                .parse()
                .unwrap(),
        );
        headers
    }

    fn begin_status(
        ledger: &RelayReceiptLedger,
        headers: &HeaderMap,
        now: DateTime<Utc>,
    ) -> StatusCode {
        let pin = RelayReceiptPin::new("Claude", "Stop", Some("session"), &json!({}), headers);
        match ledger.begin(headers, pin, now) {
            RelayReceiptBegin::Respond(response) => response.status,
            other => panic!("expected response, got {other:?}"),
        }
    }

    #[test]
    fn managed_inflight_deadline_never_reissues_fresh() {
        let ledger = RelayReceiptLedger::default();
        let now = Utc::now();
        let headers = managed_headers(now);
        let pin = RelayReceiptPin::new("Claude", "Stop", Some("session"), &json!({}), &headers);
        let mut executions = 0;
        for (time, expected) in [
            (now, None),
            (now, Some(StatusCode::TOO_EARLY)),
            (now + chrono::Duration::minutes(30), Some(StatusCode::GONE)),
        ] {
            match ledger.begin(&headers, pin.clone(), time) {
                RelayReceiptBegin::Fresh(_) => {
                    executions += 1;
                    assert_eq!(expected, None);
                }
                RelayReceiptBegin::Respond(response) => assert_eq!(Some(response.status), expected),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(executions, 1);
        let mut changed = headers.clone();
        changed.insert(
            RELAY_DEADLINE_HEADER,
            (now + chrono::Duration::minutes(40))
                .to_rfc3339()
                .parse()
                .unwrap(),
        );
        assert_eq!(
            begin_status(&ledger, &changed, now + chrono::Duration::minutes(30)),
            StatusCode::CONFLICT
        );
    }
}
