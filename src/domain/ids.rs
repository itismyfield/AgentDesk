use std::fmt;
use std::num::{NonZeroU64, ParseIntError};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChannelId(#[serde(with = "snowflake")] NonZeroU64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MessageId(#[serde(with = "snowflake")] NonZeroU64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UserId(#[serde(with = "snowflake")] NonZeroU64);

macro_rules! impl_snowflake_id {
    ($name:ident) => {
        impl $name {
            #[track_caller]
            pub const fn new(id: u64) -> Self {
                match NonZeroU64::new(id) {
                    Some(id) => Self(id),
                    None => panic!(concat!(
                        "Attempted to call ",
                        stringify!($name),
                        "::new with invalid (0) value"
                    )),
                }
            }

            pub const fn get(self) -> u64 {
                self.0.get()
            }

            pub fn created_at(&self) -> DateTime<Utc> {
                const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
                DateTime::from_timestamp_millis(DISCORD_EPOCH_MS + (self.get() >> 22) as i64)
                    .expect("42-bit snowflake timestamp is in range")
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }

        impl FromStr for $name {
            type Err = ParseIntError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                value.parse().map(Self)
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self(NonZeroU64::MIN)
            }
        }

        impl From<u64> for $name {
            fn from(id: u64) -> Self {
                Self::new(id)
            }
        }

        impl From<NonZeroU64> for $name {
            fn from(id: NonZeroU64) -> Self {
                Self(id)
            }
        }

        impl From<$name> for NonZeroU64 {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl From<$name> for u64 {
            fn from(id: $name) -> Self {
                id.get()
            }
        }

        impl From<$name> for i64 {
            fn from(id: $name) -> Self {
                id.get() as i64
            }
        }

        impl PartialEq<u64> for $name {
            fn eq(&self, other: &u64) -> bool {
                self.get() == *other
            }
        }
    };
}

impl_snowflake_id!(ChannelId);
impl_snowflake_id!(MessageId);
impl_snowflake_id!(UserId);

mod snowflake {
    use std::fmt;
    use std::num::NonZeroU64;

    use serde::de::{Error, Visitor};
    use serde::{Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(id: &NonZeroU64, ser: S) -> Result<S::Ok, S::Error> {
        ser.collect_str(id)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<NonZeroU64, D::Error> {
        de.deserialize_any(SnowflakeVisitor)
    }

    struct SnowflakeVisitor;

    impl Visitor<'_> for SnowflakeVisitor {
        type Value = NonZeroU64;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a non-zero string or integer snowflake")
        }

        fn visit_i64<E: Error>(self, value: i64) -> Result<Self::Value, E> {
            self.visit_u64(u64::try_from(value).map_err(E::custom)?)
        }

        fn visit_u64<E: Error>(self, value: u64) -> Result<Self::Value, E> {
            NonZeroU64::new(value).ok_or_else(|| E::custom("invalid value, expected non-zero"))
        }

        fn visit_str<E: Error>(self, value: &str) -> Result<Self::Value, E> {
            value.parse().map_err(E::custom)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snowflake_string_and_integer_fixtures_keep_legacy_wire() {
        for raw in [1, 42, u64::MAX] {
            for wire in [raw.to_string(), format!("\"{raw}\"")] {
                let channel: ChannelId = serde_json::from_str(&wire).unwrap();
                let message: MessageId = serde_json::from_str(&wire).unwrap();
                let user: UserId = serde_json::from_str(&wire).unwrap();
                assert_eq!(user.get(), raw);
                assert_eq!((channel.get(), message.get()), (raw, raw));
                for encoded in [
                    serde_json::to_string(&channel).unwrap(),
                    serde_json::to_string(&message).unwrap(),
                    serde_json::to_string(&user).unwrap(),
                ] {
                    assert_eq!(encoded, format!("\"{raw}\""));
                }
            }
        }
        for wire in ["0", "\"0\"", "-1", "\"opaque\""] {
            assert!(serde_json::from_str::<ChannelId>(wire).is_err());
            assert!(serde_json::from_str::<MessageId>(wire).is_err());
            assert!(serde_json::from_str::<UserId>(wire).is_err());
        }
    }
}
