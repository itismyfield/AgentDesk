use serde_json::Value;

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

pub fn single_receipt_origin(origins: &[String], source_count: usize) -> Option<&str> {
    match origins {
        [origin] if source_count <= 1 => Some(origin),
        [_, reference] if source_count <= 1 && is_receipt_reference(reference) => Some(reference),
        _ => None,
    }
}
