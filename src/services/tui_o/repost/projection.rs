use std::collections::BTreeMap;

use sqlx::Row;
use sqlx::postgres::PgPool;

use super::identity::{IDENTITY_VERSION, SPLIT_VERSION, payload_sha256, piece_of};
use super::o_piece_delivery::{LedgerError, kind_name, provider_name, to_pg};
use crate::services::tui_o::shadow::UnitKey;
use crate::services::tui_o::store::ledger::{LedgerState, PieceDisposition, PieceRecord};

type Stored = (String, String, String, i64);

#[derive(Default)]
pub enum ReceiptOverlay {
    #[default]
    Disabled,
    Known {
        channel: u64,
        receipted: BTreeMap<Stored, (String, Option<i64>)>,
    },
    Unknown(String),
}

impl ReceiptOverlay {
    pub(crate) async fn load(pool: &PgPool, channel: u64, sender: u64) -> Self {
        match receipted(pool, channel, sender).await {
            Ok(receipted) => Self::Known { channel, receipted },
            Err(error) => Self::Unknown(error.to_string()),
        }
    }

    fn receipt(&self, record: &PieceRecord) -> Option<&(String, Option<i64>)> {
        let Self::Known { channel, receipted } = self else {
            return None;
        };
        let key = piece_of(record)?;
        let unit = key.unit();
        let stored = (
            provider_name(unit.provider).to_owned(),
            unit.native_key.clone(),
            kind_name(unit.kind).to_owned(),
            i64::from(key.piece_index()),
        );
        receipted.get(&stored).filter(|(sha, _)| {
            unit.channel_id == *channel && *sha == payload_sha256(&record.payload)
        })
    }

    pub(crate) fn message(&self, record: &PieceRecord) -> Option<u64> {
        self.receipt(record)?.1?.try_into().ok()
    }

    pub(crate) fn disposition(
        &self,
        ledger: &LedgerState,
        unit: &UnitKey,
        index: u32,
    ) -> PieceDisposition {
        match ledger.disposition(unit, index) {
            PieceDisposition::Blocked { .. } | PieceDisposition::Authorized { .. }
                if ledger
                    .latest_piece(unit, index)
                    .is_some_and(|(_, record)| self.receipt(record).is_some()) =>
            {
                PieceDisposition::Settled
            }
            local => local,
        }
    }

    pub(crate) fn blocked(&self, ledger: &LedgerState) -> Option<(u64, u16)> {
        (0..ledger.next_serial())
            .filter_map(|serial| ledger.piece(serial))
            .filter(|piece| ledger.excluded(&piece.unit_key).is_none())
            .find_map(
                |piece| match self.disposition(ledger, &piece.unit_key, piece.piece_index) {
                    PieceDisposition::Blocked { serial, status } => Some((serial, status)),
                    _ => None,
                },
            )
    }
}

async fn receipted(
    pool: &PgPool,
    channel: u64,
    sender: u64,
) -> Result<BTreeMap<Stored, (String, Option<i64>)>, LedgerError> {
    let sql = "SELECT d.provider, d.native_key, d.kind, d.piece_index, d.payload_sha256,
               CASE WHEN count(*)=1 THEN min(r.message_id) END AS message_id
               FROM o_piece_delivery d JOIN o_piece_receipts r
               USING (channel_id,provider,native_key,kind,piece_index)
               WHERE d.channel_id = $1 AND d.identity_version = $2
               AND d.split_version = $3 AND d.sender_id = $4 AND r.author_id = d.sender_id
               GROUP BY d.provider,d.native_key,d.kind,d.piece_index,d.payload_sha256";
    let rows = sqlx::query(sql)
        .bind(channel.to_string())
        .bind(IDENTITY_VERSION)
        .bind(SPLIT_VERSION)
        .bind(to_pg(sender, "sender")?)
        .fetch_all(pool)
        .await?;
    let mut receipted = BTreeMap::new();
    for row in rows {
        let stored = (
            row.try_get("provider")?,
            row.try_get("native_key")?,
            row.try_get("kind")?,
            row.try_get("piece_index")?,
        );
        receipted.insert(
            stored,
            (row.try_get("payload_sha256")?, row.try_get("message_id")?),
        );
    }
    Ok(receipted)
}
