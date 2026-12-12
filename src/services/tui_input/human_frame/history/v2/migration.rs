//! Reads the history file under the registry lock: a V1 store becomes passive evidence only in
//! the transaction that publishes it, and any other envelope is refused without a write.
use super::*;

/// What a missing history file reads as; it migrates to an empty V2 snapshot.
pub(super) const MISSING: &str = "{\"entries\":[]}";

/// One parse of the file: a V2 snapshot as written, or a V1 store as passive evidence.
impl Decoded {
    pub(super) fn into_snapshot(self) -> Snapshot {
        match self {
            Self::Legacy(store) => Snapshot {
                version: 2,
                passive: store
                    .entries
                    .into_iter()
                    .map(|entry| Passive {
                        registration: None,
                        state: if entry.events.is_empty() {
                            "retained"
                        } else {
                            "settled"
                        }
                        .into(),
                        entry: Some(entry),
                        retired_at: None,
                    })
                    .map(Digested::from)
                    .collect(),
                ..Default::default()
            },
            Self::V2(snapshot) => snapshot,
        }
    }
}

pub(super) enum Decoded {
    Legacy(Store),
    V2(Snapshot),
}

/// Decodes the typed snapshot directly for the common case.
/// Typed decode errors fall back to the rollback reader's last-value-wins semantics.
pub(super) fn decode(raw: &str) -> Result<Decoded, String> {
    let head: Envelope = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    let decoded = if let Some(version) = head.version {
        if !matches!(version.as_u64(), Some(2 | 3)) || head.entries {
            return Err("unsupported frame history envelope".into());
        }
        serde_json::from_str(raw).map(Decoded::V2)
    } else {
        serde_json::from_str(raw).map(Decoded::Legacy)
    };
    decoded.or_else(|_| decode_compat(raw))
}

fn decode_compat(raw: &str) -> Result<Decoded, String> {
    let value = compat::parse(raw.as_bytes())?;
    if compat::envelope(&value)? {
        serde_json::from_value(value).map(Decoded::V2)
    } else {
        serde_json::from_value(value).map(Decoded::Legacy)
    }
    .map_err(|e| e.to_string())
}

/// Checks the two top-level keys used by `compat::envelope` and skips other values.
/// `null` counts as present, repeated keys keep their last value, and top-level lists fall through to V1.
struct Envelope {
    version: Option<Value>,
    entries: bool,
}

impl<'de> Deserialize<'de> for Envelope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> serde::de::Visitor<'de> for Visit {
            type Value = Envelope;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a frame history object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Envelope, A::Error> {
                let mut head = Envelope {
                    version: None,
                    entries: false,
                };
                while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                    match key.as_ref() {
                        "version" => head.version = Some(map.next_value()?),
                        "entries" => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                            head.entries = true;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(head)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Envelope, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(Envelope {
                    version: None,
                    entries: false,
                })
            }
        }
        deserializer.deserialize_any(Visit)
    }
}
