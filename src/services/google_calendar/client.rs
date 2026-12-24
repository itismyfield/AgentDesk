use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use reqwest::{Client, Response, StatusCode, Url};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::io::AsyncReadExt;

use super::sync::{CalendarSource, Change, Page, SyncError};
use crate::db::integration_sync::GoogleEvent;

const SCOPE: &str = "https://www.googleapis.com/auth/calendar.events.readonly";
const CALENDAR_READONLY: &str = "https://www.googleapis.com/auth/calendar.readonly";
const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct Credentials {
    client_id: String,
    client_secret: String,
    refresh_token: String,
}

#[derive(Deserialize)]
struct AccessToken {
    access_token: String,
    token_type: String,
    scope: String,
}

pub(super) struct GoogleClient {
    http: Client,
    token: String,
    endpoint: Url,
}

impl GoogleClient {
    pub(super) async fn connect(path: &Path, calendar: &str) -> Result<Self, SyncError> {
        if calendar.trim().is_empty() {
            return Err(SyncError::Authentication);
        }
        let mut bytes = Vec::new();
        tokio::fs::File::open(path)
            .await
            .map_err(|_| SyncError::Authentication)?
            .take(65537)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| SyncError::Authentication)?;
        if bytes.len() > 65536 {
            return Err(SyncError::Authentication);
        }
        let credentials: Credentials =
            serde_json::from_slice(&bytes).map_err(|_| SyncError::Authentication)?;
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| SyncError::Unreachable)?;
        let response = http
            .post("https://oauth2.googleapis.com/token")
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", &credentials.client_id),
                ("client_secret", &credentials.client_secret),
                ("refresh_token", &credentials.refresh_token),
                ("scope", SCOPE),
            ])
            .send()
            .await
            .map_err(|_| SyncError::Unreachable)?;
        if !response.status().is_success() {
            return Err(SyncError::Authentication);
        }
        let token: AccessToken = response_json(response, 65536)
            .await
            .map_err(|_| SyncError::Authentication)?;
        if token.access_token.is_empty()
            || !token.token_type.eq_ignore_ascii_case("Bearer")
            || token.scope.trim().is_empty()
            || !token
                .scope
                .split_whitespace()
                .all(|scope| matches!(scope, SCOPE | CALENDAR_READONLY))
        {
            return Err(SyncError::Authentication);
        }
        let mut endpoint = Url::parse("https://www.googleapis.com/calendar/v3/calendars")
            .map_err(|_| SyncError::Authentication)?;
        endpoint
            .path_segments_mut()
            .map_err(|_| SyncError::Authentication)?
            .push(calendar)
            .push("events");
        Ok(Self {
            http,
            token: token.access_token,
            endpoint,
        })
    }
}

#[async_trait::async_trait]
impl CalendarSource for GoogleClient {
    async fn page(
        &self,
        sync_token: Option<&str>,
        page_token: Option<&str>,
    ) -> Result<Page, SyncError> {
        let params = list_parameters(sync_token, page_token);
        let response = self
            .http
            .get(self.endpoint.clone())
            .bearer_auth(&self.token)
            .query(&params)
            .send()
            .await
            .map_err(|_| SyncError::Unreachable)?;
        match response.status() {
            StatusCode::GONE => return Err(SyncError::Gone),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(SyncError::Authentication);
            }
            status if status.is_success() => {}
            _ => return Err(SyncError::Unreachable),
        }
        let page: WirePage = response_json(response, MAX_PAGE_BYTES).await?;
        let timezone = page.time_zone.as_deref();
        let changes = page
            .items
            .into_iter()
            .map(|item| item.change(timezone))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page {
            changes,
            next_page_token: page.next_page_token,
            next_sync_token: page.next_sync_token,
        })
    }
}

pub(crate) fn list_parameters<'a>(
    sync_token: Option<&'a str>,
    page_token: Option<&'a str>,
) -> Vec<(&'a str, &'a str)> {
    let mut params = vec![
        ("singleEvents", "true"),
        ("showDeleted", "true"),
        ("maxResults", "2500"),
        (
            "fields",
            "nextPageToken,nextSyncToken,timeZone,items(id,status,summary,description,start,end,updated,htmlLink)",
        ),
    ];
    if let Some(token) = sync_token {
        params.push(("syncToken", token));
    }
    if let Some(token) = page_token {
        params.push(("pageToken", token));
    }
    params
}

async fn response_json<T: DeserializeOwned>(
    mut response: Response,
    limit: usize,
) -> Result<T, SyncError> {
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(SyncError::Invalid);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| SyncError::Unreachable)? {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(SyncError::Invalid);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| SyncError::Invalid)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePage {
    next_page_token: Option<String>,
    next_sync_token: Option<String>,
    time_zone: Option<String>,
    #[serde(default)]
    items: Vec<WireEvent>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireEvent {
    id: String,
    status: Option<String>,
    summary: Option<String>,
    description: Option<String>,
    start: Option<WireTime>,
    end: Option<WireTime>,
    updated: Option<DateTime<Utc>>,
    html_link: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTime {
    date: Option<NaiveDate>,
    date_time: Option<String>,
    time_zone: Option<String>,
}

fn parse_time(value: &str, zone: Option<&str>) -> Result<DateTime<Utc>, SyncError> {
    if let Ok(date) = DateTime::parse_from_rfc3339(value) {
        return Ok(date.with_timezone(&Utc));
    }
    let tz: chrono_tz::Tz = zone
        .ok_or(SyncError::Invalid)?
        .parse()
        .map_err(|_| SyncError::Invalid)?;
    let local = NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f")
        .map_err(|_| SyncError::Invalid)?;
    tz.from_local_datetime(&local)
        .single()
        .map(|dt| dt.with_timezone(&Utc))
        .ok_or(SyncError::Invalid)
}

impl WireEvent {
    fn change(self, calendar_zone: Option<&str>) -> Result<Change, SyncError> {
        if self.id.trim().is_empty() {
            return Err(SyncError::Invalid);
        }
        if self.status.as_deref() == Some("cancelled") {
            return Ok(Change::Cancelled(self.id));
        }
        let start = self.start.ok_or(SyncError::Invalid)?;
        let end = self.end.ok_or(SyncError::Invalid)?;
        let timezone = start.time_zone.as_deref().or(calendar_zone);
        let (starts_at, ends_at, start_date, end_date) = match (
            start.date,
            end.date,
            start.date_time.as_deref(),
            end.date_time.as_deref(),
        ) {
            (Some(start), Some(end), None, None) if start < end => {
                (None, None, Some(start), Some(end))
            }
            (None, None, Some(start_text), Some(end_text)) => {
                let starts_at = parse_time(start_text, timezone)?;
                let ends_at = parse_time(end_text, end.time_zone.as_deref().or(timezone))?;
                if starts_at >= ends_at {
                    return Err(SyncError::Invalid);
                }
                (Some(starts_at), Some(ends_at), None, None)
            }
            _ => return Err(SyncError::Invalid),
        };
        let url = self.html_link.filter(|link| {
            Url::parse(link).is_ok_and(|url| {
                url.scheme() == "https"
                    && (url.host_str() == Some("calendar.google.com")
                        || url.host_str() == Some("www.google.com")
                            && url.path().starts_with("/calendar/"))
                    && url.username().is_empty()
                    && url.password().is_none()
            })
        });
        Ok(Change::Event(GoogleEvent {
            event_id: self.id,
            title: self.summary.unwrap_or_default(),
            description: self.description.unwrap_or_default(),
            starts_at,
            ends_at,
            start_date,
            end_date,
            time_zone: timezone.map(str::to_owned),
            url,
            updated_at: self.updated.ok_or(SyncError::Invalid)?,
        }))
    }
}
