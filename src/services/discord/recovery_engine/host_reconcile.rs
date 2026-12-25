#![cfg_attr(not(test), allow(dead_code))]

use sqlx::PgPool;

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
};
use crate::services::session_host::{HostRecovery, recover};
use crate::services::{session_host::HerdrExecutionMatch, session_host::HerdrExecutionReader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostReconcile {
    NotHosted,
    Herdr(HerdrExecutionMatch),
    Pending(HerdrExecutionMatch),
    Missing,
    Unresolved(String),
}

impl HostReconcile {
    pub fn admits_reconnect(&self) -> bool {
        *self == Self::Herdr(HerdrExecutionMatch::Match)
    }
}

pub fn reconcile_hosted(lookup: &HostedLookup, reader: &dyn HerdrExecutionReader) -> HostReconcile {
    match lookup {
        HostedLookup::Found(found) => reconcile_record(&found.record, reader),
        other => HostReconcile::Unresolved(format!("{other:?}")),
    }
}

fn reconcile_record(record: &HostedRecord, reader: &dyn HerdrExecutionReader) -> HostReconcile {
    use HerdrExecutionMatch::{Match, Mismatch, Unknown};
    let record = match record {
        HostedRecord::Legacy => return HostReconcile::NotHosted,
        HostedRecord::Known(record) => record,
        HostedRecord::Unknown(_) => {
            return HostReconcile::Unresolved("unreadable hosted record".to_string());
        }
    };
    let verdict = match record.state {
        HostedState::Bound => HostReconcile::Herdr,
        HostedState::Pending => HostReconcile::Pending,
        HostedState::Retired => {
            return HostReconcile::Unresolved("retired hosted record".to_string());
        }
    };
    match recover(record, reader) {
        HostRecovery::SameExecution => verdict(Match),
        HostRecovery::Gone => HostReconcile::Missing,
        HostRecovery::Withheld(why) => verdict(Mismatch(why)),
        HostRecovery::Unknown(why) => verdict(Unknown(why)),
    }
}

pub async fn reconcile_hosted_session_pg(
    pool: &PgPool,
    key: HostedLookupKey<'_>,
    reader: &(dyn HerdrExecutionReader + Sync),
) -> HostReconcile {
    let lookup = load_hosted_execution_pg(pool, key).await;
    reconcile_hosted(&lookup, reader)
}

pub(in crate::services::discord) async fn claude_row(
    pool: &PgPool,
    discord_token_hash: &str,
    channel: u64,
) -> HostedLookup {
    let provider = "claude";
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash,
        channel_id: &channel.to_string(),
    };
    load_hosted_execution_pg(pool, HostedLookupKey::Canonical { provider, identity }).await
}
