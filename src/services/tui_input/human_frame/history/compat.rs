//! The rollback reader recognizes V2 without flattening it into a writable V1 store.
use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct HistoryV2 {
    pub(super) version: u32,
    pub(super) live: Vec<Entry>,
    pub(super) passive: Vec<serde_json::Value>,
}

pub(super) enum HistoryRead {
    Legacy(Store),
    ReadOnlyV2(HistoryV2),
}

/// What the V2 writer always opens with (`v2::Snapshot::encode`); a V1 store opens with
/// `entries`, and any other version or spacing takes the full read.
const V2_PREFIX: &[u8] = b"{\"version\":2,";
const V3_PREFIX: &[u8] = b"{\"version\":3,";

/// The one place history text becomes a value.
pub(super) fn parse(raw: &[u8]) -> Result<serde_json::Value, String> {
    serde_json::from_slice(raw).map_err(|e| e.to_string())
}

/// `inspect`'s envelope check on a parsed value: whether it is V2.
pub(super) fn envelope(value: &serde_json::Value) -> Result<bool, String> {
    if value.get("version").is_none() {
        return Ok(false);
    }
    if !matches!(
        value.get("version").and_then(serde_json::Value::as_u64),
        Some(2 | 3)
    ) || value.get("entries").is_some()
    {
        return Err("unsupported frame history envelope".into());
    }
    Ok(true)
}

pub(super) fn inspect(raw: &[u8]) -> Result<HistoryRead, String> {
    let value = parse(raw)?;
    if envelope(&value)? {
        let snapshot: HistoryV2 = serde_json::from_value(value).map_err(|e| e.to_string())?;
        return Ok(HistoryRead::ReadOnlyV2(snapshot));
    }
    serde_json::from_value(value)
        .map(HistoryRead::Legacy)
        .map_err(|e| e.to_string())
}

/// Whether the file opens with the V2 writer's envelope, reading at most 16 bytes. It only
/// refuses early what the full read refuses anyway; it never vouches for a valid V2 file.
pub(super) fn v2_prefix(path: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let mut head = [0u8; 16];
    let mut file = std::fs::File::open(path)?;
    let mut filled = 0;
    while filled < head.len() {
        match file.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(v2_head(&head[..filled]))
}

/// Whether `head` opens with the V2 writer's envelope.
pub(super) fn v2_head(head: &[u8]) -> bool {
    head.starts_with(V2_PREFIX) || head.starts_with(V3_PREFIX)
}

pub(super) fn read_legacy(path: &Path) -> Result<Store, String> {
    match v2_prefix(path) {
        Ok(true) => return Err("frame history V2 is read-only".into()),
        Ok(false) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Store::default()),
        Err(e) => return Err(e.to_string()),
    }
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Store::default()),
        Err(e) => return Err(e.to_string()),
    };
    match inspect(&raw)? {
        HistoryRead::Legacy(store) => Ok(store),
        HistoryRead::ReadOnlyV2(snapshot) => Err(format!(
            "frame history V2 is read-only ({} live, {} passive)",
            snapshot.live.len(),
            snapshot.passive.len()
        )),
    }
}
