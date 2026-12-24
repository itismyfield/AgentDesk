use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use sqlx::PgPool;

use crate::db::integration_sync::{self, GoogleEvent, Lease};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncError {
    Gone,
    Unreachable,
    Authentication,
    Invalid,
}

impl SyncError {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Authentication => "google_auth_unavailable",
            Self::Invalid => "google_invalid_response",
            Self::Gone | Self::Unreachable => "google_unreachable",
        }
    }
}

#[derive(PartialEq, Eq)]
pub(crate) enum Change {
    Event(GoogleEvent),
    Cancelled(String),
}

pub(crate) struct Page {
    pub changes: Vec<Change>,
    pub next_page_token: Option<String>,
    pub next_sync_token: Option<String>,
}

#[async_trait::async_trait]
pub(crate) trait CalendarSource: Send + Sync {
    async fn page(
        &self,
        sync_token: Option<&str>,
        page_token: Option<&str>,
    ) -> Result<Page, SyncError>;
}

struct Batch {
    events: Vec<GoogleEvent>,
    cancelled: Vec<String>,
    token: String,
}

async fn read_all(source: &impl CalendarSource, token: Option<&str>) -> Result<Batch, SyncError> {
    let mut page_token = None;
    let mut pages = HashSet::new();
    let mut changes: BTreeMap<String, Change> = BTreeMap::new();
    let mut total_bytes = 0usize;
    for _ in 0..128 {
        let page = source.page(token, page_token.as_deref()).await?;
        for change in page.changes {
            let id = match &change {
                Change::Event(event) => {
                    total_bytes = total_bytes.saturating_add(
                        event.title.len()
                            + event.description.len()
                            + event.url.as_ref().map_or(0, String::len)
                            + event.time_zone.as_ref().map_or(0, String::len)
                            + 256,
                    );
                    &event.event_id
                }
                Change::Cancelled(id) => id,
            };
            total_bytes = total_bytes.saturating_add(id.len() + 64);
            if total_bytes > 96 * 1024 * 1024 || changes.len() > 100_000 {
                return Err(SyncError::Invalid);
            }
            match changes.entry(id.clone()) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(change);
                }
                std::collections::btree_map::Entry::Occupied(slot) if slot.get() == &change => {}
                _ => return Err(SyncError::Invalid),
            }
        }
        if let Some(next) = page.next_page_token {
            if page.next_sync_token.is_some()
                || next.trim().is_empty()
                || !pages.insert(next.clone())
            {
                return Err(SyncError::Invalid);
            }
            page_token = Some(next);
            continue;
        }
        let token = page
            .next_sync_token
            .filter(|t| !t.trim().is_empty())
            .ok_or(SyncError::Invalid)?;
        let (mut events, mut cancelled) = (Vec::new(), Vec::new());
        for change in changes.into_values() {
            match change {
                Change::Event(event) => events.push(event),
                Change::Cancelled(id) => cancelled.push(id),
            }
        }
        return Ok(Batch {
            events,
            cancelled,
            token,
        });
    }
    Err(SyncError::Invalid)
}

pub(crate) async fn run_claimed(
    pool: &PgPool,
    owner: &str,
    calendar: &str,
    lease: &Lease,
    source: &impl CalendarSource,
) -> Result<(), sqlx::Error> {
    let deadline = Duration::from_secs(110);
    let result = tokio::time::timeout(deadline, async {
        let mut full = lease.sync_token.is_none();
        let mut result = read_all(source, lease.sync_token.as_deref()).await;
        if matches!(result, Err(SyncError::Gone)) && !full {
            if !integration_sync::invalidate(pool, owner, calendar, lease).await? {
                return Ok::<_, sqlx::Error>(None);
            }
            full = true;
            result = read_all(source, None).await;
        }
        Ok(Some((full, result)))
    })
    .await;
    match result {
        Ok(Ok(Some((full, Ok(batch))))) => {
            integration_sync::commit(
                pool,
                owner,
                calendar,
                lease,
                full,
                &batch.events,
                &batch.cancelled,
                &batch.token,
            )
            .await?;
        }
        Ok(Ok(Some((_, Err(err))))) => {
            integration_sync::fail(pool, owner, calendar, lease, err.reason()).await?;
        }
        Ok(Ok(None)) => {}
        Ok(Err(err)) => return Err(err),
        Err(_) => {
            integration_sync::fail(
                pool,
                owner,
                calendar,
                lease,
                SyncError::Unreachable.reason(),
            )
            .await?
        }
    }
    Ok(())
}
