//! Settling a POST whose result is unknown: read history after the anchor and match the exact
//! payload from this bot. Nothing here posts, and "not seen" never licenses a repost.

use std::future::Future;
use std::time::Duration;

use super::{DiscordPort, SeenMessage};
pub use super::{FIRST_LOOK, LAST_LOOK};
pub use crate::services::tui_o::payload::echo_text;
use crate::services::tui_o::store::ledger::input_notices::{MigrationHistory, NoticeState};

pub const HISTORY_PAGE: usize = 100;
pub const MAX_PAGES: usize = 10;
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Bounds a whole settlement, so it ends inside the delivery lease held over the POST.
pub const SETTLE_DEADLINE: Duration = Duration::from_secs(110);
/// How many of this bot's latest posts an empty history may be checked against.
pub(crate) const PROOF_IDS: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Posted(u64),
    Ambiguous(Vec<u64>),
    NotFound,
    Unresolved(String),
}

/// One exact match settles; several, or one while an earlier unsettled piece had the same
/// payload, stay ambiguous. `None` means no candidate yet.
pub fn judge(candidates: &[u64], earlier_same_payload: bool) -> Option<Verdict> {
    match candidates {
        [] => None,
        [only] if !earlier_same_payload => Some(Verdict::Posted(*only)),
        many => Some(Verdict::Ambiguous(many.to_vec())),
    }
}

/// A read that fails or outlasts `READ_TIMEOUT` is an error, never an empty answer.
pub async fn bounded<T>(read: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    crate::services::discord_http::within(READ_TIMEOUT, read)
        .await
        .unwrap_or_else(|| Err(format!("read exceeded {READ_TIMEOUT:?}")))
}

pub(super) async fn same_post<P: DiscordPort>(port: &P, channel: u64, id: u64, body: &str) -> bool {
    matches!(bounded(port.message(channel,id)).await, Ok(Some(m)) if m.id == id && m.author_id == port.bot_id() && echo_text(&m.content) == echo_text(body))
}

/// Reads known messages by id in order until `proves` takes one: a 404 or a message that proves
/// nothing tries the next, a failed or late read stops. `Ok(None)` means none proved anything.
pub(crate) async fn first_proof<M, T, R>(
    ids: &[u64],
    read: impl Fn(u64) -> R,
    proves: impl Fn(u64, M) -> Option<T>,
) -> Result<Option<T>, String>
where
    R: Future<Output = Result<Option<M>, String>>,
{
    for &id in ids {
        if let Some(proof) = bounded(read(id)).await?.and_then(|read| proves(id, read)) {
            return Ok(Some(proof));
        }
    }
    Ok(None)
}

/// What one bounded scan after the anchor saw.
#[derive(Default)]
struct Seen {
    /// This bot's messages whose content equals the payload, oldest first.
    exact: Vec<u64>,
    /// This bot's messages with other content: Discord may have changed the payload's text.
    altered: bool,
    /// Any message at all was listed, which only a readable history returns.
    listed: bool,
}

async fn scan<P: DiscordPort>(
    port: &P,
    channel: u64,
    anchor: u64,
    payload: &str,
    excluded: &impl Fn(&SeenMessage) -> bool,
) -> Result<Seen, String> {
    let (mut after, mut seen) = (anchor, Seen::default());
    for _ in 0..MAX_PAGES {
        let mut page = bounded(port.history_after(channel, after))
            .await
            .map_err(|error| format!("history read failed: {error}"))?;
        page.sort_by_key(|message| message.id);
        seen.listed |= !page.is_empty();
        for message in page
            .iter()
            .filter(|m| m.author_id == port.bot_id() && !m.content.is_empty() && !excluded(m))
        {
            if echo_text(&message.content) == echo_text(payload) {
                seen.exact.push(message.id);
            } else {
                seen.altered = true;
            }
        }
        match page.last() {
            Some(last) if page.len() >= HISTORY_PAGE => after = last.id,
            _ => return Ok(seen),
        }
    }
    Err(format!(
        "more than {MAX_PAGES} history pages after the anchor"
    ))
}

pub(crate) async fn scan_once<P: DiscordPort>(
    port: &P,
    channel: u64,
    anchor: u64,
    payload: &str,
    earlier: bool,
) -> Option<Verdict> {
    match bounded(scan(port, channel, anchor, payload, &|_| false)).await {
        Ok(seen) => judge(&seen.exact, earlier),
        Err(reason) => Some(Verdict::Unresolved(reason)),
    }
}

/// The last look found no exact candidate. An empty listing is also what Discord returns without
/// history permission, so it counts as absence only after one of `proof_ids` reads back by id.
async fn absent<P: DiscordPort>(port: &P, channel: u64, seen: &Seen, proof_ids: &[u64]) -> Verdict {
    if seen.altered {
        return Verdict::Unresolved("same-author non-exact message observed".into());
    }
    if seen.listed {
        return Verdict::NotFound;
    }
    let bot = port.bot_id();
    let own = |id: u64, read: SeenMessage| (read.id == id && read.author_id == bot).then_some(());
    match first_proof(proof_ids, |id| port.message(channel, id), own).await {
        Ok(Some(())) => Verdict::NotFound,
        Ok(None) => Verdict::Unresolved("empty history without read permission proof".into()),
        Err(error) => Verdict::Unresolved(format!("permission proof read failed: {error}")),
    }
}

/// Looks at `FIRST_LOOK` and again at `LAST_LOOK`, all within `SETTLE_DEADLINE`. A failed first
/// read waits for the last look, whose own failure is `Unresolved`.
pub async fn settle<P: DiscordPort>(
    port: &P,
    channel: u64,
    anchor: u64,
    payload: &str,
    earlier_same_payload: bool,
    proof_ids: &[u64],
) -> (Verdict, bool) {
    settle_filtered(
        port,
        channel,
        anchor,
        payload,
        earlier_same_payload,
        proof_ids,
        |_| false,
    )
    .await
}

/// `excluded` identifies same-bot messages already attributed to another delivery.
pub(crate) async fn settle_filtered<P: DiscordPort>(
    port: &P,
    channel: u64,
    anchor: u64,
    payload: &str,
    earlier_same_payload: bool,
    proof_ids: &[u64],
    excluded: impl Fn(&SeenMessage) -> bool,
) -> (Verdict, bool) {
    let (first_look, last_look) = port.settlement_look_delays();
    let looks = async {
        tokio::time::sleep(first_look).await;
        let first = scan(port, channel, anchor, payload, &excluded).await;
        if let Ok(seen) = &first
            && let Some(verdict) = judge(&seen.exact, earlier_same_payload)
        {
            return (verdict, false);
        }
        tokio::time::sleep(last_look - first_look).await;
        let verdict = match scan(port, channel, anchor, payload, &excluded).await {
            Err(reason) => Verdict::Unresolved(reason),
            Ok(seen) => match judge(&seen.exact, earlier_same_payload) {
                Some(verdict) => verdict,
                None => absent(port, channel, &seen, proof_ids).await,
            },
        };
        let blocked = first.is_err() || matches!(verdict, Verdict::Unresolved(_));
        (verdict, blocked)
    };
    let late = |_| {
        let reason = format!("settlement exceeded {SETTLE_DEADLINE:?}");
        (Verdict::Unresolved(reason), true)
    };
    tokio::time::timeout(SETTLE_DEADLINE, looks)
        .await
        .unwrap_or_else(late)
}

pub(super) async fn settle_notice<P: DiscordPort>(
    port: &P,
    channel: u64,
    anchor: u64,
    payload: &str,
    earlier_same_payload: bool,
    proof_ids: &[u64],
    notices: &NoticeState,
) -> (Verdict, bool) {
    if !matches!(
        notices.migration.as_ref().map(|snapshot| &snapshot.history),
        Some(MigrationHistory::Fixed { .. })
    ) {
        let reason = "legacy notice history is unavailable".into();
        return (Verdict::Unresolved(reason), true);
    }
    settle_filtered(
        port,
        channel,
        anchor,
        payload,
        earlier_same_payload,
        proof_ids,
        |message| {
            let id = message.id;
            notices.reserved_ids.contains(&id)
                || notices.imported.values().any(|reserved| *reserved == id)
                || matches!(
                    notices.migration.as_ref().map(|snapshot| &snapshot.history),
                    Some(MigrationHistory::Fixed { lower, upper }) if *lower < id && id <= *upper
                )
        },
    )
    .await
}
