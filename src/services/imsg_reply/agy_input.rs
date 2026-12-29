use std::{future::Future, num::NonZeroU64, path::PathBuf};

use sqlx::PgPool;

use crate::db::imsg_reply::Obligation;
use crate::domain::provider::ProviderKind;
use crate::services::tui_o::store::agy_spool::ImessageSource;

use super::{AdmissionInput, ReplyObligation, admission};

const HASH_PREFIX: &str = "v3:agy:";
pub const QUEUED_ORIGIN: &str = "agy_imessage_http";
pub(crate) const MISMATCH: &str = "agy_binding_mismatch";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriterSelection {
    pub root: PathBuf,
    pub destination: u64,
    pub logical_channel: u64,
    pub generation: NonZeroU64,
}

#[derive(Clone)]
pub struct WriterGate {
    destination: u64,
    pub ready: Option<WriterSelection>,
}

#[cfg(any(test, feature = "test-support"))]
impl WriterGate {
    pub fn ready(writer: WriterSelection) -> Self {
        Self {
            destination: writer.destination,
            ready: Some(writer),
        }
    }

    pub fn unready(destination: u64) -> Self {
        Self {
            destination,
            ready: None,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    pub static SELECTED_WRITER: WriterGate;
}

type WriterLookup = fn(&ProviderKind, u64, u64) -> Option<WriterGate>;

static WRITER_LOOKUP: std::sync::OnceLock<WriterLookup> = std::sync::OnceLock::new();

pub fn install_writer_lookup(lookup: WriterLookup) {
    let _ = WRITER_LOOKUP.set(lookup);
}

impl WriterGate {
    pub fn from_selection(destination: u64, ready: Option<WriterSelection>) -> Self {
        Self { destination, ready }
    }
}

pub fn selected(
    provider: &ProviderKind,
    destination: u64,
    logical_channel: u64,
) -> Option<WriterGate> {
    if *provider != ProviderKind::Antigravity || destination == 0 {
        return None;
    }
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(writer) = SELECTED_WRITER.try_with(Clone::clone) {
        return (writer.destination == destination).then_some(writer);
    }
    (WRITER_LOOKUP.get()?)(provider, destination, logical_channel)
        .filter(|writer| writer.destination == destination)
}

pub fn ready(
    provider: &ProviderKind,
    destination: u64,
    logical_channel: u64,
) -> Option<WriterSelection> {
    selected(provider, destination, logical_channel)?.ready
}

pub fn request_hash(input: &AdmissionInput<'_>, logical_channel: u64) -> String {
    format!(
        "{HASH_PREFIX}{logical_channel}:{}",
        admission::request_hash(input)
    )
}

pub(super) fn split_hash(hash: &str) -> (Option<u64>, &str) {
    if let Some((parent, canonical)) = hash
        .strip_prefix(HASH_PREFIX)
        .and_then(|value| value.split_once(':'))
        && let Ok(parent) = parent.parse()
    {
        (Some(parent), canonical)
    } else {
        (None, hash)
    }
}

#[derive(Clone)]
pub struct Admitted {
    selection: WriterSelection,
    source: ImessageSource,
    guid: String,
    author: u64,
    binding: ReplyObligation,
}

impl Admitted {
    pub fn new(
        selection: WriterSelection,
        source: ImessageSource,
        guid: String,
        author: u64,
        binding: ReplyObligation,
    ) -> Self {
        Self {
            selection,
            source,
            guid,
            author,
            binding,
        }
    }

    pub fn binding(&self) -> &ReplyObligation {
        &self.binding
    }

    pub fn for_message(&self, message: u64) -> ClaimedInput {
        ClaimedInput {
            selection: self.selection.clone(),
            source: self.source.clone(),
            guid: self.guid.clone(),
            author: self.author,
            message,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ClaimedInput {
    pub selection: WriterSelection,
    pub source: ImessageSource,
    pub guid: String,
    pub author: u64,
    pub message: u64,
}

tokio::task_local! {
    pub static ADMITTED_DELIVERY: Admitted;
    static CLAIMED_INPUT: Option<ClaimedInput>;
}

pub fn claimed() -> Option<ClaimedInput> {
    CLAIMED_INPUT.try_with(Clone::clone).ok().flatten()
}

pub async fn with_claim<T>(input: Option<ClaimedInput>, future: impl Future<Output = T>) -> T {
    CLAIMED_INPUT.scope(input, future).await
}

pub async fn bound_row(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel: u64,
    message: u64,
    include_started: bool,
) -> Result<Option<Obligation>, sqlx::Error> {
    let Some(pool) = pool.filter(|_| {
        *provider == ProviderKind::Antigravity
            && !crate::services::tui_input::input_key::is_discord_key(message)
    }) else {
        return Ok(None);
    };
    let episode = include_started.then(|| super::episode::turn(provider, channel, message));
    crate::db::imsg_reply::read_agy_binding(pool, channel, message, episode.as_deref()).await
}

#[derive(Debug)]
pub enum RestoreError {
    Retry(&'static str),
    Mismatch(String),
}

pub(crate) async fn reject(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    receipt: &crate::db::turns::TurnReceipt<'_>,
    origin: &str,
) -> Result<(), sqlx::Error> {
    use crate::services::message_outbox::{
        OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx,
    };
    let content = if ImessageSource::from_card(origin).is_some() {
        sqlx::query(
            "UPDATE discord_chat_cards SET revision=revision+1,status='active',
            delivery_state='idle',pending_origin=NULL,pending_user_id=NULL,pending_payload=NULL
            WHERE card_token=split_part($1,':',2) AND pending_origin=$1 AND channel_id::text=$2
            AND provider=$3 AND expires_at>now()",
        )
        .bind(origin)
        .bind(receipt.channel_id)
        .bind(receipt.provider)
        .execute(&mut **tx)
        .await?;
        "카드 선택을 전달하지 못했습니다. 단추를 다시 눌러 주세요."
    } else if origin.starts_with("handoff:") {
        "넘겨받기 완료를 전달하지 못했습니다. 이 채널에 이어서 진행해 달라고 보내 주세요."
    } else {
        "아이메시지를 전달하지 못했습니다. 같은 내용을 새 메시지로 보내 주세요."
    };
    enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
        tx,
        OutboxMessage {
            target: &format!("channel:{}", receipt.channel_id),
            content: &crate::domain::outbound::alert_origin::prepend_operational_alert_origin(
                content,
            ),
            bot: receipt.provider,
            source: "retained_input_notice",
            reason_code: Some(MISMATCH),
            session_key: Some(receipt.turn_id),
        },
    )
    .await
    .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
    Ok(())
}

pub fn restore_bound(
    row: &Obligation,
    provider: &ProviderKind,
    (channel, message): (u64, u64),
    author: u64,
    text: &str,
) -> Result<ClaimedInput, RestoreError> {
    let mismatch = || RestoreError::Mismatch(row.origin_id.clone());
    let parent = split_hash(&row.request_hash).0.ok_or_else(mismatch)?;
    let card = ImessageSource::from_card(&row.origin_id).filter(|_| row.source == "external");
    let mut input = AdmissionInput {
        origin_id: &row.origin_id,
        agent_id: &row.agent_id,
        provider: provider.as_str(),
        channel_id: channel,
        author_id: author,
        source: if card.is_some() {
            "a2ui_card"
        } else {
            "imessage"
        },
        text,
    };
    if row.source == "external"
        && row.origin_id.starts_with("handoff:")
        && row.request_hash != request_hash(&input, parent)
    {
        input.source = "handoff";
    }
    if Some(row.person_id) != i64::try_from(author).ok()
        || row.channel_id != channel.to_string()
        || !matches!(row.admission.as_str(), "admitting" | "admitted" | "unknown")
        || row.request_hash != request_hash(&input, parent)
    {
        return Err(mismatch());
    }
    let source = card
        .or_else(|| ImessageSource::from_guid(&row.origin_id))
        .ok_or_else(mismatch)?;
    let selection =
        ready(provider, channel, parent).ok_or(RestoreError::Retry("agy writer unavailable"))?;
    if selection.logical_channel != parent {
        return Err(mismatch());
    }
    Ok(ClaimedInput {
        selection,
        source,
        guid: row.origin_id.clone(),
        author,
        message,
    })
}
