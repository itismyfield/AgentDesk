//! Native delivery evidence per Discord message: an executed result or a confirmed membership
//! receipt. A refused attempt of a delivered message has no unsent input left to report.
use super::*;
use std::collections::HashSet;

/// The (channel, message) pairs some native attempt of one provider delivered.
#[derive(Default)]
pub struct Delivered(HashSet<(u64, u64)>);

impl Delivered {
    /// The evidence in the registry at `path`; a missing registry holds none.
    pub fn read(path: &Path, provider: &str) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(raw) => Self::decode(&raw, provider),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.to_string()),
        }
    }

    pub fn contains(&self, channel: u64, message: u64) -> bool {
        self.0.contains(&(channel, message))
    }

    fn decode(raw: &str, provider: &str) -> Result<Self, String> {
        let migration::Decoded::V2(snapshot) = migration::decode(raw)? else {
            return Ok(Self::default());
        };
        let live = snapshot
            .live
            .iter()
            .map(|bound| (&bound.registration, Some(&bound.entry)));
        let planned = snapshot.planned.iter().map(|r| (r, None));
        let passive = snapshot
            .passive
            .iter()
            .filter_map(|p| p.registration.as_ref().map(|r| (r, p.entry.as_ref())));
        let mut delivered = HashSet::new();
        for (registration, entry) in live.chain(planned).chain(passive) {
            if registration.key["attempt"]["provider"] != provider {
                continue;
            }
            let Some(settlement) = &registration.native_settlement else {
                continue;
            };
            let executed = settlement
                .outcome
                .as_ref()
                .is_some_and(|o| o.disposition == native::Disposition::Executed);
            // The native receipt CAS writes a user or command row only after key evidence.
            let member = settlement.extra.get("any_key") == Some(&Value::Bool(true))
                && entry.is_some_and(|entry| {
                    entry.events.iter().any(|event| {
                        matches!(event.kind.as_str(), "user" | "command") && event.row.is_some()
                    })
                });
            if !executed && !member {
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
            let channel = settlement.ticket.channel_id;
            delivered.extend(messages.map(|message| (channel, message)));
        }
        Ok(Self(delivered))
    }
}

/// First inputs with a cleaned-up native execution, keyed by channel, message and generation.
pub fn settled_first_inputs(
    path: &Path,
    provider: &str,
) -> Result<HashSet<(u64, u64, u64)>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(error.to_string()),
    };
    let migration::Decoded::V2(snapshot) = migration::decode(&raw)? else {
        return Ok(HashSet::new());
    };
    let registrations = snapshot
        .live
        .iter()
        .map(|bound| &bound.registration)
        .chain(snapshot.planned.iter())
        .chain(
            snapshot
                .passive
                .iter()
                .filter_map(|p| p.registration.as_ref()),
        );
    let mut settled = HashSet::new();
    for registration in registrations.filter(|r| r.key["attempt"]["provider"] == provider) {
        let Some(settlement) = &registration.native_settlement else {
            continue;
        };
        if snapshot.version != 3 {
            return Err("native frame history requires a v3 envelope".into());
        }
        if let Err(error) = settlement.validate(registration) {
            tracing::warn!(
                provider,
                channel_id = settlement.ticket.channel_id,
                message_id = registration.key["identity"]["primary"].as_u64(),
                %error,
                "skipping invalid native settlement during intake sweep"
            );
            continue;
        }
        if settlement.cleanup_complete
            && settlement
                .outcome
                .as_ref()
                .is_some_and(|o| o.disposition == native::Disposition::Executed)
            && let Some(episode) = &settlement.ticket.owning_episode
        {
            settled.insert((
                settlement.ticket.channel_id,
                episode.user_message_id,
                episode.generation,
            ));
        }
    }
    Ok(settled)
}

/// The boot records custody preserves, read once with the delivery evidence they are judged by.
pub fn boot_custody_records(path: &Path, provider: &str) -> Result<Vec<Value>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.to_string()),
    };
    let records = native::boot_records_in(&raw, provider)?;
    if !records.iter().any(refused) {
        return Ok(records);
    }
    let delivered = Delivered::decode(&raw, provider)?;
    let superseded = |record: &Value| {
        let ticket = &record["settlement"]["ticket"];
        let message = ticket["owning_episode"]["user_message_id"]
            .as_u64()
            .or_else(|| ticket["key"]["identity"]["primary"].as_u64());
        let channel = ticket["channel_id"].as_u64();
        refused(record)
            && channel
                .zip(message)
                .is_some_and(|(channel, message)| delivered.contains(channel, message))
    };
    Ok(records.into_iter().filter(|r| !superseded(r)).collect())
}

fn refused(record: &Value) -> bool {
    record["settlement"]["not_sent"] == true
}
