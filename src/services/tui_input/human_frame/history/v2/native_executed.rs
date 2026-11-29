//! Boot custody leaves out a refused native attempt once another attempt executed its message.
use super::*;
use std::collections::HashSet;

/// The boot records custody preserves; a refused attempt whose message another attempt executed
/// has no input left to report.
pub fn boot_custody_records(path: &Path, provider: &str) -> Result<Vec<Value>, String> {
    let records = native::boot_records(path, provider)?;
    if !records.iter().any(refused) {
        return Ok(records);
    }
    let executed = executed_messages(path, provider)?;
    let superseded = |record: &Value| {
        let ticket = &record["settlement"]["ticket"];
        let message = ticket["owning_episode"]["user_message_id"]
            .as_u64()
            .or_else(|| ticket["key"]["identity"]["primary"].as_u64());
        let channel = ticket["channel_id"].as_u64();
        refused(record)
            && channel
                .zip(message)
                .is_some_and(|(c, _)| executed.iter().any(|(ch, _)| *ch == c))
    };
    Ok(records.into_iter().filter(|r| !superseded(r)).collect())
}

fn refused(record: &Value) -> bool {
    record["settlement"]["not_sent"] == true
}

/// Every (channel, message) an executed attempt carried, whether or not its cleanup finished.
fn executed_messages(path: &Path, provider: &str) -> Result<HashSet<(u64, u64)>, String> {
    let raw = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let migration::Decoded::V2(snapshot) = migration::decode(&raw)? else {
        return Ok(HashSet::new());
    };
    let registrations = snapshot
        .live
        .iter()
        .map(|bound| &bound.registration)
        .chain(&snapshot.planned)
        .chain(
            snapshot
                .passive
                .iter()
                .filter_map(|p| p.registration.as_ref()),
        );
    let mut executed = HashSet::new();
    for registration in registrations.filter(|r| r.key["attempt"]["provider"] == provider) {
        let Some(settlement) = &registration.native_settlement else {
            continue;
        };
        let disposition = settlement.outcome.as_ref().map(|o| &o.disposition);
        if disposition != Some(&native::Disposition::Executed) {
            continue;
        }
        let identity = &registration.key["identity"];
        let sources = identity["sources"].as_array().into_iter().flatten();
        let messages = std::iter::once(&identity["primary"])
            .chain(sources.map(|source| &source["message_id"]))
            .filter_map(Value::as_u64)
            .chain(
                settlement
                    .ticket
                    .owning_episode
                    .iter()
                    .map(|e| e.user_message_id),
            );
        executed.extend(messages.map(|message| (settlement.ticket.channel_id, message)));
    }
    Ok(executed)
}
