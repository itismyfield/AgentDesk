use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::ChoiceRequest;
use crate::services::agent_protocol::choice::SurveyAnswer;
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
pub(crate) const WRITTEN_ANSWERS: &str = "x-agentdesk-written-answers";
pub(crate) const LIFETIME: u64 = 86390;

pub(crate) fn decision(allow: bool) -> Value {
    let behavior = if allow { "allow" } else { "deny" };
    json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":behavior}}})
}

pub(crate) const RESPONSE_BYTES: usize = 4096;
const JOIN_STEPS: usize = 4096;

fn joins_ambiguously(labels: &[&str]) -> bool {
    let words: Vec<_> = labels.iter().map(|label| format!("{label}, ")).collect();
    let mut open = Vec::new();
    for (i, short) in words.iter().enumerate() {
        for (j, long) in words.iter().enumerate().filter(|(j, _)| *j != i) {
            let tail = long.strip_prefix(short.as_str());
            open.extend(tail.map(|t| (t, 1u64 << j, 1u64 << i)));
        }
    }
    let mut seen = HashSet::new();
    while let Some(state) = open.pop() {
        if seen.len() == JOIN_STEPS {
            return true;
        }
        if !seen.insert(state) {
            continue;
        }
        let (tail, ahead, behind) = state;
        for (i, word) in words.iter().enumerate() {
            let taken = behind | 1 << i;
            if behind == taken {
                continue;
            }
            if word == tail {
                if taken != ahead {
                    return true;
                }
            } else if let Some(rest) = tail.strip_prefix(word.as_str()) {
                open.push((rest, ahead, taken));
            } else if let Some(rest) = word.strip_prefix(tail) {
                open.push((rest, taken, ahead));
            }
        }
    }
    false
}

pub(crate) fn survey(input: &Value, writes: bool) -> Option<Vec<ChoiceRequest>> {
    let asked = input["questions"].as_array()?;
    if !(1..=4).contains(&asked.len()) {
        return None;
    }
    let mut titles = HashSet::new();
    let mut questions = Vec::new();
    let mut longest = Vec::new();
    for q in asked {
        let title = q["question"].as_str().filter(|t| !t.trim().is_empty())?;
        let mut question = ChoiceRequest::question(q, "options", "label", None)?;
        let ChoiceRequest::Question {
            options,
            multiple,
            written,
            ..
        } = &mut question
        else {
            return None;
        };
        *written = writes;
        let labels: Vec<&str> = options.iter().map(|(label, _)| label.as_str()).collect();
        let distinct = labels.iter().collect::<HashSet<_>>().len() == labels.len();
        if !titles.insert(title) || !distinct || *multiple && joins_ambiguously(&labels) {
            return None;
        }
        longest.push(if *multiple {
            json!(labels)
        } else {
            let size = |label: &&str| json!(label).to_string().len();
            json!([labels.into_iter().max_by_key(size)?])
        });
        questions.push(question);
    }
    fits(json!(longest)).then_some(questions)
}

pub fn fits(picked: Value) -> bool {
    let signed = json!({"selected":wire(picked),"proof":"0".repeat(64)});
    signed.to_string().len() <= RESPONSE_BYTES
}

pub(crate) fn wire(mut picked: Value) -> Value {
    match picked.as_array_mut().map(Vec::as_mut_slice) {
        Some([only]) => only.take(),
        _ => picked,
    }
}

pub(crate) fn selection(input: &Value, selected: Value) -> Option<Value> {
    let questions = survey(input, true)?;
    let bare = selected.is_object() || selected[0].is_string();
    let picked: Vec<SurveyAnswer> = if questions.len() == 1 && bare {
        vec![serde_json::from_value(selected).ok()?]
    } else {
        serde_json::from_value(selected).ok()?
    };
    if picked.len() != questions.len() {
        return None;
    }
    let mut answers = serde_json::Map::new();
    for (question, answer) in questions.iter().zip(picked) {
        let ChoiceRequest::Question { title, .. } = question else {
            return None;
        };
        if !question.accepts(&answer) {
            return None;
        }
        answers.insert(title.clone(), answer.text().into());
    }
    let mut updated = input.clone();
    updated["answers"] = answers.into();
    let mut reply = decision(true);
    reply["hookSpecificOutput"]["decision"]["updatedInput"] = updated;
    Some(reply)
}

pub(crate) fn identity(wire: &str, session: &str, binding: &str, payload: &Value) -> String {
    let bytes = serde_json::to_vec(&(wire, session, binding, payload)).expect("JSON payload");
    format!("hook-v1/{}", blake3::hash(&bytes))
}

pub(crate) fn proof(
    key: &[u8; 32],
    id: &str,
    attempt: &str,
    answer: impl std::fmt::Display,
) -> blake3::Hash {
    blake3::keyed_hash(key, format!("{id}:{attempt}:{answer}").as_bytes())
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
