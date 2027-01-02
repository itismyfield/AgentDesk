use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::body::{Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio::sync::{Semaphore, SemaphorePermit, watch};
use tokio::time::{Instant, timeout_at};

use super::routes::etag::{json_etag, revalidate};
use super::single_flight::KeyedLocks;
use crate::error::{AppError, ErrorCode};

const SEATS: usize = 4;
const SEAT_WAIT: Duration = Duration::from_secs(2);
const MAX_KEPT: usize = 500;
const MAX_AGE: Duration = Duration::from_secs(30);
const MAX_AGE_WITHOUT_NOTICES: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(in crate::server) enum Topic {
    Decision,
    Project,
    Agent,
    Calendar,
    MyTask,
    User,
    Turn,
    Routine,
}

const TOPICS: usize = Topic::Routine as usize + 1;

pub(in crate::server) type Topics = &'static [Topic];

pub(in crate::server) const ONLY_WHILE_READING: Topics = &[];

impl Topic {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "decision" => Self::Decision,
            "project" | "project_item" | "pipeline" => Self::Project,
            "agent" => Self::Agent,
            "calendar" => Self::Calendar,
            "my_task" => Self::MyTask,
            "user" => Self::User,
            "turn" => Self::Turn,
            "routine" => Self::Routine,
            _ => return None,
        })
    }
}

struct Kept {
    started: Arrival,
    headers: HeaderMap,
    etag: String,
    body: Bytes,
}

impl Kept {
    fn answer(&self, asked: &HeaderMap) -> Response {
        let mut response = revalidate(asked, &self.etag, || self.body.clone().into_response());
        response.headers_mut().extend(self.headers.clone());
        response
    }
}

#[derive(Clone, Copy)]
struct Arrival {
    topics: Topics,
    changes: u64,
    at: Instant,
}

pub(in crate::server) struct DashboardReads {
    listening: watch::Receiver<bool>,
    changes: [AtomicU64; TOPICS],
    kept: Mutex<HashMap<String, Arc<Kept>>>,
    reading: KeyedLocks,
    seats: Semaphore,
}

impl DashboardReads {
    pub fn new(listening: watch::Receiver<bool>) -> Arc<Self> {
        Arc::new(Self {
            listening,
            changes: Default::default(),
            kept: Mutex::default(),
            reading: KeyedLocks::default(),
            seats: Semaphore::new(SEATS),
        })
    }

    pub fn for_read(request: &Request) -> Option<Arc<Self>> {
        Self::of(request).filter(|_| is_read(request))
    }

    fn of(request: &Request) -> Option<Arc<Self>> {
        request.extensions().get().cloned()
    }

    pub fn changed(&self, topic: &str) {
        match Topic::named(topic) {
            Some(topic) => self.count(topic as usize),
            None => self.all_changed(),
        }
    }

    pub fn all_changed(&self) {
        (0..TOPICS).for_each(|topic| self.count(topic));
    }

    fn count(&self, topic: usize) {
        self.changes[topic].fetch_add(1, Ordering::SeqCst);
    }

    fn changes(&self, topics: Topics) -> u64 {
        let counts = topics.iter().map(|topic| &self.changes[*topic as usize]);
        counts.map(|count| count.load(Ordering::SeqCst)).sum()
    }

    fn kept(&self) -> MutexGuard<'_, HashMap<String, Arc<Kept>>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn max_age(&self, topics: Topics) -> Duration {
        match (topics.is_empty(), *self.listening.borrow()) {
            (true, _) => Duration::ZERO,
            (false, true) => MAX_AGE,
            (false, false) => MAX_AGE_WITHOUT_NOTICES,
        }
    }

    fn arrival(&self, topics: Topics) -> Arrival {
        Arrival {
            topics,
            changes: self.changes(topics),
            at: Instant::now(),
        }
    }

    fn serves(&self, Kept { started, .. }: &Kept, arrival: Arrival) -> bool {
        started.changes >= arrival.changes
            && started.at + self.max_age(started.topics) >= arrival.at
    }

    fn current(&self, key: &str, arrival: Arrival) -> Option<Arc<Kept>> {
        let kept = self.kept().get(key).cloned();
        kept.filter(|kept| self.serves(kept, arrival))
    }

    fn keep(&self, key: String, answer: Arc<Kept>) {
        if self.changes(answer.started.topics) != answer.started.changes {
            return;
        }
        let mut kept = self.kept();
        kept.retain(|_, kept| self.serves(kept, self.arrival(kept.started.topics)));
        if kept.len() >= MAX_KEPT && !kept.contains_key(&key) {
            let oldest = kept.iter().min_by_key(|(_, kept)| kept.started.at);
            if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
                kept.remove(&oldest);
            }
        }
        kept.insert(key, answer);
    }

    pub async fn seat(&self, arrived: Instant) -> Result<SemaphorePermit<'_>, Response> {
        match timeout_at(arrived + SEAT_WAIT, self.seats.acquire()).await {
            Ok(Ok(seat)) => Ok(seat),
            _ => Err(busy()),
        }
    }

    pub async fn read(
        self: Arc<Self>,
        topics: Topics,
        viewer: &str,
        mut request: Request,
        next: Next,
    ) -> Response {
        let arrival = self.arrival(topics);
        let mut query: Vec<_> = request.uri().query().unwrap_or("").split('&').collect();
        query.sort_unstable();
        let key = format!("{viewer} {}?{}", request.uri().path(), query.join("&"));
        let asked = request.headers().clone();
        if let Some(kept) = self.current(&key, arrival) {
            return kept.answer(&asked);
        }
        *request.method_mut() = Method::GET;
        request.headers_mut().remove(header::IF_NONE_MATCH);
        let reads = Arc::clone(&self);
        let reading = key.clone();
        let read = self.reading.run_detached(&key, async move {
            match reads.current(&reading, arrival) {
                Some(kept) => Ok(kept),
                None => reads.compute(reading, arrival, request, next).await,
            }
        });
        match read.await {
            Ok(Ok(kept)) => kept.answer(&asked),
            Ok(Err(response)) => response,
            Err(error) => {
                tracing::error!(%error, "dashboard read stopped");
                AppError::internal("dashboard read stopped").into_response()
            }
        }
    }

    async fn compute(
        &self,
        key: String,
        arrival: Arrival,
        request: Request,
        next: Next,
    ) -> Result<Arc<Kept>, Response> {
        let _seat = self.seat(arrival.at).await?;
        let started = self.arrival(arrival.topics);
        let (parts, body) = next.run(request).await.into_parts();
        if parts.status != StatusCode::OK || parts.headers.contains_key(header::SET_COOKIE) {
            return Err(Response::from_parts(parts, body));
        }
        let body = to_bytes(body, usize::MAX)
            .await
            .map_err(|error| AppError::internal(error.to_string()).into_response())?;
        let mut headers = parts.headers;
        headers.remove(header::CONTENT_LENGTH);
        headers
            .entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("no-cache"));
        let answer = Arc::new(Kept {
            started,
            etag: json_etag(&String::from_utf8_lossy(&body)),
            headers,
            body,
        });
        self.keep(key, Arc::clone(&answer));
        Ok(answer)
    }
}

fn is_read(request: &Request) -> bool {
    matches!(*request.method(), Method::GET | Method::HEAD)
}

fn busy() -> Response {
    let error = AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Database,
        "too many dashboard reads are running; try again shortly",
    );
    let error = error.with_context("reason", "dashboard_busy");
    ([(header::RETRY_AFTER, "1")], error).into_response()
}

pub(in crate::server) async fn shared(
    State(topics): State<Topics>,
    request: Request,
    next: Next,
) -> Response {
    match DashboardReads::for_read(&request) {
        Some(reads) => reads.read(topics, "", request, next).await,
        None => next.run(request).await,
    }
}

pub(in crate::server) async fn seated(request: Request, next: Next) -> Response {
    let Some(reads) = DashboardReads::of(&request) else {
        return next.run(request).await;
    };
    match reads.seat(Instant::now()).await {
        Ok(_seat) => next.run(request).await,
        Err(busy) => busy,
    }
}

pub(in crate::server) async fn seat_own_writes(request: Request, next: Next) -> Response {
    if is_read(&request) {
        return next.run(request).await;
    }
    seated(request, next).await
}

pub(in crate::server) async fn count_own_writes(request: Request, next: Next) -> Response {
    let reads = DashboardReads::of(&request).filter(|_| !is_read(&request));
    let response = next.run(request).await;
    if let Some(reads) = reads {
        reads.all_changed();
    }
    response
}

#[cfg(test)]
mod tests;
