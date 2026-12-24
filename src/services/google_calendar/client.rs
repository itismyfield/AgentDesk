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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{calendar, integration_sync, test_postgres_db::TestPostgresDb};
    use axum::{Json, extract::Query, response::IntoResponse, routing::get};
    use serde_json::json;
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    #[tokio::test]
    async fn google_http_sync_keeps_instant_events_and_resumes_from_its_token_pg() {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let session = crate::db::user_sessions::Secret::generate();
        sqlx::query(
            "INSERT INTO user_sessions(token_hash,user_id,discord_user_id,secure,expires_at)
             VALUES ($1,'u_owner','42',true,now()+interval '30 days')",
        )
        .bind(&session.hash)
        .execute(&pool)
        .await
        .unwrap();

        let reads = Arc::new(Mutex::new(Vec::new()));
        let seen = reads.clone();
        let google = axum::Router::new().route(
            "/events",
            get(
                move |Query(query): Query<HashMap<String, String>>| async move {
                    let token = query.get("syncToken").cloned();
                    let page = query.get("pageToken").cloned();
                    seen.lock().unwrap().push((token.clone(), page.clone()));
                    let event = |id: &str, end: &str| {
                        json!({
                            "id": id, "status": "confirmed", "summary": id,
                            "start": {"dateTime": "2026-12-24T00:00:00+09:00"},
                            "end": {"dateTime": end},
                            "updated": "2026-12-24T01:02:03Z",
                        })
                    };
                    match (token.as_deref(), page.as_deref()) {
                        (None, None) => Json(json!({
                            "items": [event("instant", "2026-12-24T00:00:00+09:00")],
                            "nextPageToken": "p2",
                        }))
                        .into_response(),
                        (None, Some("p2")) => Json(json!({
                            "items": [event("meeting", "2026-12-24T01:00:00+09:00")],
                            "nextSyncToken": "first",
                        }))
                        .into_response(),
                        (Some("first"), None) => Json(json!({
                            "items": [{"id": "meeting", "status": "cancelled"}],
                            "nextSyncToken": "second",
                        }))
                        .into_response(),
                        _ => StatusCode::GONE.into_response(),
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, google).await.unwrap() });
        let client = GoogleClient {
            http: Client::builder().no_proxy().build().unwrap(),
            token: "fixture".into(),
            endpoint: Url::parse(&format!("http://{address}/events")).unwrap(),
        };

        let shown = async |from: &str, to: &str| {
            let range = calendar::Range {
                from: from.parse().unwrap(),
                to: to.parse().unwrap(),
                workspace: None,
                after: None,
                limit: 10,
            };
            let selection = calendar::Selection::Google {
                owner: "42",
                calendar: "primary",
            };
            let mut conn = pool.acquire().await.unwrap();
            calendar::entries(&mut conn, selection, &range)
                .await
                .unwrap()
                .into_iter()
                .map(|row| row.entry.id)
                .collect::<Vec<_>>()
        };
        for expected in [
            vec!["google:instant", "google:meeting"],
            vec!["google:instant"],
            vec!["google:instant", "google:meeting"],
        ] {
            sqlx::query("UPDATE google_calendar_sync SET checked_at=now()-interval '61 seconds'")
                .execute(&pool)
                .await
                .unwrap();
            let lease = integration_sync::claim(&pool, "42", "primary", &session.hash)
                .await
                .unwrap()
                .unwrap();
            super::super::sync::run_claimed(&pool, "42", "primary", &lease, &client)
                .await
                .unwrap();
            assert_eq!(shown("2026-12-24", "2026-12-25").await, expected);
            assert!(shown("2026-12-23", "2026-12-24").await.is_empty());
        }
        let read = |token: Option<&str>, page: Option<&str>| {
            (token.map(str::to_owned), page.map(str::to_owned))
        };
        assert_eq!(
            *reads.lock().unwrap(),
            [
                read(None, None),
                read(None, Some("p2")),
                read(Some("first"), None),
                read(Some("second"), None),
                read(None, None),
                read(None, Some("p2")),
            ]
        );
        pool.close().await;
        fixture.drop().await;
    }
}
