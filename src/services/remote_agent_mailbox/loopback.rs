use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::{Json, Router, routing::post};
use tokio::net::TcpListener;

use super::*;

async fn receive(
    State((pool, mailbox)): State<(PgPool, Mailbox)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(reply): Json<Reply>,
) -> StatusCode {
    if !peer.ip().is_loopback()
        || headers.contains_key(header::ORIGIN)
        || headers.get(header::HOST).and_then(|h| h.to_str().ok())
            != Some(mailbox.replies.to_string().as_str())
    {
        return StatusCode::FORBIDDEN;
    }
    match store::receive(&pool, &mailbox, reply).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(Error::Denied) => StatusCode::NOT_FOUND,
        Err(Error::InvalidInput | Error::Secret) => StatusCode::BAD_REQUEST,
        Err(Error::Expired) => StatusCode::GONE,
        Err(Error::Conflict | Error::Busy) => StatusCode::CONFLICT,
        Err(Error::Storage) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

pub(super) async fn serve(
    pool: PgPool,
    mailbox: Mailbox,
    listener: TcpListener,
) -> std::io::Result<()> {
    if !mailbox.local_only() || listener.local_addr()? != mailbox.replies {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let app = Router::new()
        .route("/replies", post(receive))
        .layer(DefaultBodyLimit::max(16_384))
        .with_state((pool, mailbox));
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
}

async fn register(client: &reqwest::Client, mailbox: &Mailbox, wake: &Wake) -> WakeResult {
    let Ok(remaining) = (wake.deadline_at - Utc::now()).to_std() else {
        return WakeResult::Rejected;
    };
    if remaining.is_zero() {
        return WakeResult::Rejected;
    }
    let result = client
        .post(format!("http://{}/requests", mailbox.register))
        .timeout(remaining.min(Duration::from_secs(8)))
        .json(wake)
        .send()
        .await;
    match result {
        Ok(response) if response.status().is_success() => WakeResult::Accepted,
        Ok(response)
            if response.status().is_client_error()
                && response.status() != StatusCode::REQUEST_TIMEOUT =>
        {
            WakeResult::Rejected
        }
        Err(error) if error.is_connect() => WakeResult::Rejected,
        _ => WakeResult::Unknown,
    }
}

pub(super) async fn pump(pool: &PgPool, mailbox: &Mailbox) -> Result<(), Error> {
    if !mailbox.local_only() {
        return Err(Error::InvalidInput);
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| Error::Storage)?;
    let attempts = store::begin_wake(pool, mailbox).await?;
    let client = &client;
    let results = futures::future::join_all(attempts.into_iter().map(|wake| async move {
        let outcome = register(client, mailbox, &wake).await;
        store::finish_wake(pool, mailbox, wake.request_id, outcome).await
    }))
    .await;
    results.into_iter().collect()
}

async fn poll(pool: &PgPool, mailbox: Option<&Mailbox>) {
    let mut interval = tokio::time::interval(Duration::from_secs(3));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut prune_at = Instant::now();
    loop {
        interval.tick().await;
        if let Err(error) = store::expire_due(pool).await {
            tracing::warn!(%error, "remote mailbox expiry unavailable");
        }
        if Instant::now() >= prune_at {
            if let Err(error) = store::prune_content(pool).await {
                tracing::warn!(%error, "remote mailbox retention unavailable");
            }
            prune_at = Instant::now() + Duration::from_secs(60);
        }
        if let Some(mailbox) = mailbox
            && let Err(error) = pump(pool, mailbox).await
        {
            tracing::warn!(%error, "remote mailbox handoff unavailable");
        }
    }
}

pub async fn run(pool: Arc<PgPool>) {
    let Some(mailbox) = remote_agents::local_mailbox().filter(|m| m.local_only()) else {
        return poll(&pool, None).await;
    };
    loop {
        match TcpListener::bind(mailbox.replies).await {
            Ok(listener) => {
                tokio::select! {
                    _ = serve(pool.as_ref().clone(), mailbox.clone(), listener) => (),
                    _ = poll(&pool, Some(mailbox)) => (),
                }
            }
            Err(_) => tracing::warn!("remote mailbox reply listener unavailable"),
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), poll(&pool, None)).await;
    }
}
