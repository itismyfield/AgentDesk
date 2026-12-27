use super::*;

pub(super) fn absorbed_hashes(value: &Value) -> Option<Vec<String>> {
    if value["type"] != "queue-operation"
        || value["operation"] != "remove"
        || value["reason"] != "absorbed_mid_turn"
        || value["isMeta"] == true
        || value["isSidechain"] == true
    {
        return None;
    }
    Some(receipt::exact_hashes(&exact_body(&value["content"])?))
}

pub(super) fn accepts_row(registration: &Registration, value: &Fact) -> bool {
    registration.receipts.is_empty()
        || value
            .row
            .as_deref()
            .is_some_and(|uuid| registration.receipts.iter().any(|known| known == uuid))
}
