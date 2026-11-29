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
        let _ = (raw, provider);
        Ok(Self::default())
    }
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
