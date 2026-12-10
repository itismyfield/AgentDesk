//! The rollback reader recognizes V2 without flattening it into a writable V1 store.
use super::*;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

pub(super) use crate::utils::parsed_bytes::reuse;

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

/// One parse of the history file, shared by every reader of the same bytes.
pub(super) struct Parsed {
    pub(super) value: Arc<serde_json::Value>,
    v2: bool,
    /// The class hashes a V2 history marks as injected; `None` when `live` is not a list.
    known: Option<std::collections::HashSet<String>>,
    notice: OnceLock<NoticeIndex>,
}

impl Parsed {
    pub(super) fn build(raw: &[u8]) -> Result<Self, String> {
        let value = parse(raw)?;
        let v2 = matches!(
            value.get("version").and_then(serde_json::Value::as_u64),
            Some(2 | 3)
        ) && value.get("entries").is_none();
        let known = v2.then(|| known_hashes(&value)).flatten();
        Ok(Self {
            value: Arc::new(value),
            v2,
            known,
            notice: OnceLock::new(),
        })
    }

    /// Rows that can affect this Claude session, in ledger order. Bound rows with missing
    /// ownership fields still reach the decoder so malformed data fails closed.
    pub(super) fn notice_rows<'a>(
        &'a self,
        session: &str,
    ) -> impl Iterator<Item = (Option<Result<Arc<Entry>, String>>, &'a serde_json::Value)> {
        let index = self.notice.get_or_init(|| NoticeIndex::build(&self.value));
        let own = index.sessions.get(session).map_or(&[][..], Vec::as_slice);
        let mut uncertain = index.uncertain.iter().peekable();
        let mut own = own.iter().peekable();
        std::iter::from_fn(move || {
            let next = match (own.peek(), uncertain.peek()) {
                (Some(a), Some(b)) if a.row > b.row => uncertain.next(),
                (Some(_), _) => own.next(),
                (None, _) => uncertain.next(),
            };
            next.map(|indexed| {
                let (raw, registration) = indexed.row.values(&self.value);
                let entry = (!raw.is_null())
                    .then(|| indexed.decoded.get_or_init(|| decode_bound(raw)).clone());
                (entry, registration)
            })
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum NoticeRow {
    Live(usize),
    Passive(usize),
    Planned(usize),
}

impl NoticeRow {
    fn values(self, value: &serde_json::Value) -> (&serde_json::Value, &serde_json::Value) {
        static NO_ENTRY: serde_json::Value = serde_json::Value::Null;
        match self {
            Self::Live(at) => {
                let row = &value["live"][at];
                (row, &row["registration"])
            }
            Self::Passive(at) => {
                let row = &value["passive"][at];
                (&row["entry"], &row["registration"])
            }
            Self::Planned(at) => (&NO_ENTRY, &value["planned"][at]),
        }
    }
}

struct IndexedNoticeRow {
    row: NoticeRow,
    decoded: OnceLock<Result<Arc<Entry>, String>>,
}

#[derive(Default)]
struct NoticeIndex {
    sessions: HashMap<String, Vec<IndexedNoticeRow>>,
    uncertain: Vec<IndexedNoticeRow>,
}

impl NoticeIndex {
    fn build(value: &serde_json::Value) -> Self {
        let live = value["live"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(at, _)| NoticeRow::Live(at));
        let passive = value["passive"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, row)| row["state"] != "abandoned")
            .map(|(at, _)| NoticeRow::Passive(at));
        let planned = value["planned"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(at, _)| NoticeRow::Planned(at));
        let mut index = Self::default();
        for row in live.chain(passive).chain(planned) {
            let (entry, registration) = row.values(value);
            let attempt = &registration["key"]["attempt"];
            let (provider, session) = if entry.is_null() {
                (
                    attempt["provider"].as_str(),
                    attempt["target"]["owner"].as_str(),
                )
            } else {
                (entry["provider"].as_str(), entry["session"].as_str())
            };
            let indexed = IndexedNoticeRow {
                row,
                decoded: OnceLock::new(),
            };
            match (provider, session) {
                (Some("claude"), Some(session)) => {
                    index
                        .sessions
                        .entry(session.to_owned())
                        .or_default()
                        .push(indexed);
                }
                (None, _) | (_, None) if !entry.is_null() => index.uncertain.push(indexed),
                _ => {}
            }
        }
        index
    }
}

/// Decoded rows survive a ledger reload when the entry bytes are unchanged.
fn decode_bound(raw: &serde_json::Value) -> Result<Arc<Entry>, String> {
    static ENTRIES: LazyLock<Mutex<HashMap<blake3::Hash, Arc<Entry>>>> =
        LazyLock::new(Mutex::default);
    let bytes = serde_json::to_vec(raw).map_err(|error| error.to_string())?;
    let digest = blake3::hash(&bytes);
    let mut entries = ENTRIES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(entry) = entries.get(&digest) {
        return Ok(Arc::clone(entry));
    }
    let entry = Arc::new(Entry::deserialize(raw).map_err(|error| error.to_string())?);
    if entries.len() >= 2 * CAPACITY {
        entries.clear();
    }
    entries.insert(digest, Arc::clone(&entry));
    Ok(entry)
}

/// The file's parse, or `None` when it cannot be read or parsed.
pub(super) fn parsed(path: &Path) -> Option<Arc<Parsed>> {
    super::stamped::read(path, Parsed::build).ok()?.ok()
}

fn v2_value(path: &Path) -> Option<Arc<serde_json::Value>> {
    let parsed = parsed(path)?;
    parsed.v2.then(|| Arc::clone(&parsed.value))
}

fn known_hashes(value: &serde_json::Value) -> Option<std::collections::HashSet<String>> {
    let class = |v: &serde_json::Value| v["class_hash"].as_str().map(str::to_owned);
    // An abandoned frame was proven never pasted, so it marks no native row as injected.
    let passive = || {
        value["passive"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["state"] != "abandoned")
    };
    let bound = value["live"]
        .as_array()?
        .iter()
        .chain(passive().filter_map(|p| p.get("entry")))
        .filter_map(class);
    let planned = value
        .get("planned")
        .and_then(|p| p.as_array())
        .into_iter()
        .flatten()
        .filter_map(|p| class(&p["frame"]));
    let unbound = passive().filter_map(|p| class(&p["registration"]["frame"]));
    Some(bound.chain(planned).chain(unbound).collect())
}

pub(super) fn known_v2(path: &Path, hashes: &[String]) -> Option<bool> {
    let parsed = parsed(path)?;
    let known = parsed.v2.then_some(parsed.known.as_ref()).flatten()?;
    Some(hashes.iter().any(|hash| known.contains(hash)))
}

pub(super) fn screen_frames_v2(path: &Path) -> Option<Vec<(String, String)>> {
    let value = v2_value(path)?;
    let entries = value["live"].as_array()?.iter().chain(
        value["passive"]
            .as_array()?
            .iter()
            .filter(|p| p["state"] == "retained")
            .filter_map(|p| p.get("entry")),
    );
    Some(
        entries
            .filter(|e| {
                e["provider"] == "claude" && e["events"].as_array().is_some_and(Vec::is_empty)
            })
            .filter_map(|e| {
                Some((
                    e["session"].as_str()?.into(),
                    e["screen_prefix"].as_str()?.into(),
                ))
            })
            .filter(|(_, prefix): &(String, String)| !prefix.is_empty())
            .collect(),
    )
}
