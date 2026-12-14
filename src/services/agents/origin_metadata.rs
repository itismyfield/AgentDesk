use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use super::delegation::{CallerRoute, Delegation, DelegationOrigin, read_route};
use super::input_result::{start_metadata_with_delegation, start_metadata_with_origin};

pub(super) const ORIGIN_PREFIX: &str = "dlg:";
pub(super) const REFERENCE_PREFIX: &str = "dlg:ref:";
pub(super) const REFERENCE_FIELD: &str = "delegation_receipt_ref";

pub const MAX_ORIGIN_ID_LEN: usize = 256;

/// The metadata path every start carries its origin on, shared with the deliver route.
const ORIGIN_POINTER: &str = "/human_input/origin_id";

pub(super) fn raw_metadata_origin(metadata: Option<&Value>) -> Option<&str> {
    metadata?.pointer(ORIGIN_POINTER)?.as_str()
}

/// The origin a start request carried, if any.
pub fn metadata_origin_id(metadata: Option<&Value>) -> Option<String> {
    let origin = raw_metadata_origin(metadata)?.trim();
    (!origin.is_empty() && origin.len() <= MAX_ORIGIN_ID_LEN).then(|| origin.to_string())
}

/// The public input ID and any server-owned delegation reference carried to its receipt.
pub fn metadata_receipt_origins(metadata: Option<&Value>) -> impl Iterator<Item = String> {
    let origin = metadata_origin_id(metadata);
    let reference = origin.as_ref().and_then(|_| {
        metadata?
            .get(REFERENCE_FIELD)?
            .as_str()
            .filter(|reference| is_receipt_reference(reference))
            .map(String::from)
    });
    origin.into_iter().chain(reference)
}

pub fn is_receipt_reference(reference: &str) -> bool {
    reference
        .strip_prefix(REFERENCE_PREFIX)
        .is_some_and(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
}

pub async fn validate_delegated_start(
    pool: Option<&PgPool>,
    (provider, channel, message): (&str, u64, u64),
    named_worker: Option<&str>,
    metadata: Option<&Value>,
) -> Result<bool, String> {
    let origins: Vec<_> = metadata_receipt_origins(metadata).collect();
    if !names_delegation(origins.iter()) {
        return Ok(false);
    }
    let pool = pool.ok_or("delegation route unavailable")?;
    let route = read_route(pool, &origins[1])
        .await
        .map_err(|error| error.to_string())?
        .ok_or("delegation route unavailable")?;
    if !route.matches_live((provider, channel, channel, message), &origins)
        || named_worker.is_some_and(|worker| !route.is_worker(worker))
    {
        return Err("delegation execution target changed".into());
    }
    Ok(true)
}

pub fn names_delegation<T: AsRef<str>>(mut origins: impl Iterator<Item = T>) -> bool {
    let (Some(origin), Some(reference)) = (origins.next(), origins.next()) else {
        return false;
    };
    origins.next().is_none()
        && !origin.as_ref().is_empty()
        && receipt_reference(origin.as_ref()) == reference.as_ref()
}

pub(super) fn receipt_reference(origin_id: &str) -> String {
    [REFERENCE_PREFIX, &hex::encode(Sha256::digest(origin_id))].concat()
}

pub(super) fn valid_worker(agent: &str) -> bool {
    !agent.is_empty()
        && agent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

#[derive(Debug)]
pub struct HandoffOrigin {
    pub metadata: Option<Value>,
    pub delegation: Option<Delegation>,
    pub route: Option<CallerRoute>,
}

pub async fn handoff_origin(
    pool: &PgPool,
    from_agent_id: &str,
    to_agent_id: &str,
    delegation: bool,
    origin_id: Option<&str>,
    metadata: Option<Value>,
) -> Result<HandoffOrigin, (u16, &'static str)> {
    if !delegation {
        let metadata = start_metadata_with_origin(metadata, origin_id).map_err(|e| (400, e))?;
        return Ok(HandoffOrigin {
            metadata,
            delegation: None,
            route: None,
        });
    }
    let caller = origin_id.map(str::trim).filter(|id| !id.is_empty());
    let requester = from_agent_id.trim();
    let worker = to_agent_id.trim();
    let unavailable = (503, "delegation_requester_unavailable");
    if !valid_worker(worker) {
        return Err((400, "delegation_worker_id_unsupported"));
    }
    let (metadata, stored) = if let Some(id) = caller {
        if id.contains('\0') {
            return Err((400, "origin_id_invalid"));
        }
        let mut metadata = start_metadata_with_origin(metadata, Some(id)).map_err(|e| (400, e))?;
        let reference = receipt_reference(id);
        let stored = read_route(pool, &reference)
            .await
            .map_err(|_| unavailable)?;
        if stored
            .as_ref()
            .is_some_and(|route| !route.same_requester_and_worker(id, requester, worker))
        {
            return Err((400, "origin_id_conflict"));
        }
        if let Some(metadata) = &mut metadata {
            metadata[REFERENCE_FIELD] = Value::String(reference);
        }
        (metadata, stored)
    } else {
        (metadata, None)
    };
    if let Some(route) = stored {
        if route.run.is_none() {
            return Err((409, "delegation_history_unproven"));
        }
        return Ok(HandoffOrigin {
            metadata,
            delegation: Some(route.delegation()),
            route: Some(route),
        });
    }
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pool, requester)
        .await
        .map_err(|_| unavailable)?
        .ok_or((404, "delegation_requester_not_found"))?;
    let channel = bindings.primary_channel().and_then(|channel| {
        crate::config::resolve_channel_alias(&channel)
            .or_else(|| channel.parse::<u64>().ok())
            .filter(|id| *id > 0)
    });
    let (Some(channel), Some(provider)) = (channel, bindings.resolved_primary_provider_kind())
    else {
        return Err((422, "delegation_requester_has_no_channel"));
    };
    let (origin_id, mut metadata) = match caller {
        Some(id) => (id.to_owned(), metadata),
        None => {
            let origin = DelegationOrigin::new(channel, worker).map_err(|e| (400, e))?;
            let metadata =
                start_metadata_with_delegation(metadata, &origin).map_err(|e| (400, e))?;
            (origin.id(), metadata)
        }
    };
    if let Some(metadata) = &mut metadata {
        metadata[REFERENCE_FIELD] = Value::String(receipt_reference(&origin_id));
    }
    let route = CallerRoute::unreserved(origin_id, (requester, channel, &provider), worker);
    Ok(HandoffOrigin {
        metadata,
        delegation: Some(route.delegation()),
        route: Some(route),
    })
}

pub fn request_fingerprint(mut request: Value) -> String {
    request.sort_all_objects();
    hex::encode(Sha256::digest(request.to_string()))
}
