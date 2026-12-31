use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, DefaultBodyLimit, MatchedPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use futures::{Stream, StreamExt};
use tokio::net::TcpListener;
use tokio::time::Instant;

use super::*;

const BIND_RETRY: Duration = Duration::from_secs(3);
const DUE_RETRY: Duration = Duration::from_millis(500);
const ERROR_RETRY: Duration = Duration::from_secs(5);

#[derive(serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Callback {
    Reply(Reply),
    Publish {
        publication_id: Uuid,
        text: String,
        service: Option<String>,
    },
    Work(work::Work),
    Capabilities {
        service: Option<String>,
    },
}

async fn receive(
    State((pool, mailbox)): State<(PgPool, Mailbox)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    path: MatchedPath,
    Json(body): Json<Callback>,
) -> Response {
    if !peer.ip().is_loopback()
        || headers.contains_key(header::ORIGIN)
        || headers.get(header::HOST).and_then(|h| h.to_str().ok())
            != Some(mailbox.replies.to_string().as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let authorized = |file: &str| {
        let path =
            crate::runtime_layout::credential_dir(&crate::config::runtime_root()?).join(file);
        let token = crate::credential::read_trimmed_token(&path)?;
        let supplied = headers
            .get(header::AUTHORIZATION)?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")?;
        (token.len() >= 32 && crate::utils::auth::constant_time_token_eq(&token, supplied))
            .then_some(())
    };
    let matches = || {
        std::iter::once("dot")
            .chain(remote_agents::pull_services())
            .filter(|service| {
                let file = if *service == "dot" {
                    "mailbox_publish_token".to_owned()
                } else {
                    format!("mailbox_publish_{service}_token")
                };
                authorized(&file).is_some()
            })
    };
    let publication = |service: Option<String>| {
        let scope = service.unwrap_or_else(|| "dot".into());
        let mut found = matches();
        if found.next()? != scope
            || found.next().is_some()
            || authorized("mailbox_work_token").is_some()
        {
            return None;
        }
        let target = remote_agents::publication(&scope)?;
        Some((scope, target))
    };
    let result = match (path.as_str(), body) {
        ("/work", Callback::Work(job))
            if authorized("mailbox_work_token").is_some() && matches().next().is_none() =>
        {
            match work::handle(&pool, job).await {
                Ok(result) => return Json(result).into_response(),
                Err(error) => Err(error),
            }
        }
        ("/replies", Callback::Reply(reply)) => store::receive(&pool, &mailbox, reply).await,
        ("/capabilities", Callback::Capabilities { service }) => {
            return Json(
                serde_json::json!({"max_utf16":8000,"publish":publication(service).is_some()}),
            )
            .into_response();
        }
        (
            "/publish",
            Callback::Publish {
                publication_id,
                text,
                service,
            },
        ) => {
            let Some((scope, target)) = publication(service) else {
                return StatusCode::FORBIDDEN.into_response();
            };
            store::publish(&pool, &scope, &target, publication_id, &text).await
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    match result {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(Error::Denied) => StatusCode::NOT_FOUND,
        Err(Error::InvalidInput | Error::Secret) => StatusCode::BAD_REQUEST,
        Err(Error::Expired) => StatusCode::GONE,
        Err(Error::Busy) => StatusCode::TOO_MANY_REQUESTS,
        Err(Error::Conflict) => StatusCode::CONFLICT,
        Err(Error::Storage) => StatusCode::SERVICE_UNAVAILABLE,
    }
    .into_response()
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
        .route("/work", post(receive))
        .route("/replies", post(receive))
        .route("/capabilities", post(receive))
        .route("/publish", post(receive))
        .layer(DefaultBodyLimit::max(65_536))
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
    let mut request = client.post(format!("http://{}/requests", mailbox.register));
    if remote_agents::is_pull(&wake.service) {
        if wake.direct {
            request = request.header("x-mailbox-direct", "1");
        }
        request = request.header("x-mailbox-deadline-ms", wake.deadline_at.timestamp_millis());
    }
    let result = request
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
        Err(error) if error.is_connect() && !remote_agents::is_pull(&wake.service) => {
            WakeResult::Rejected
        }
        _ => WakeResult::Unknown,
    }
}

pub(super) async fn pump(pool: &PgPool, mailbox: &Mailbox) -> Result<bool, Error> {
    if !mailbox.local_only() {
        return Err(Error::InvalidInput);
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| Error::Storage)?;
    let attempts = store::begin_wake(pool, mailbox, None).await?;
    let claimed = !attempts.is_empty();
    let client = &client;
    let results = futures::future::join_all(attempts.into_iter().map(|wake| async move {
        let outcome = register(client, mailbox, &wake).await;
        store::finish_wake(pool, mailbox, wake.request_id, outcome).await
    }))
    .await;
    results.into_iter().collect::<Result<(), Error>>()?;
    Ok(claimed)
}

async fn wait(wakeups: &mut (impl Stream<Item = ()> + Unpin), delay: Duration) {
    tokio::select! {
        Some(()) = wakeups.next() => {}
        () = tokio::time::sleep(delay) => {}
    }
}

async fn poll(
    pool: &PgPool,
    mailbox: &Mailbox,
    wakeups: &mut (impl Stream<Item = ()> + Unpin),
    fallback: Duration,
    reads: &tokio::sync::Notify,
) {
    loop {
        reads.notify_one();
        let delay = match pump(pool, mailbox).await {
            Ok(true) => continue,
            Ok(false) => fallback,
            Err(error) => {
                tracing::warn!(%error, "remote mailbox handoff unavailable");
                ERROR_RETRY
            }
        };
        wait(wakeups, delay).await;
    }
}

pub async fn sweep(pool: Arc<PgPool>, wakeups: impl Stream<Item = ()>, fallback: Duration) {
    tokio::pin!(wakeups);
    let mut prune_at = Instant::now();
    loop {
        let now = Instant::now();
        if now >= prune_at {
            if let Err(error) = store::prune_content(&pool).await {
                tracing::warn!(%error, "remote mailbox retention unavailable");
            }
            prune_at = now + fallback;
        }
        let next = match store::next_expiry(&pool).await {
            Ok(Some(Duration::ZERO)) => store::expire_due(&pool).await.map(|()| DUE_RETRY),
            next => next.map(|due| due.map_or(fallback, |due| due.min(fallback))),
        };
        let delay = next.unwrap_or_else(|error| {
            tracing::warn!(%error, "remote mailbox expiry unavailable");
            ERROR_RETRY
        });
        wait(&mut wakeups, delay).await;
    }
}

pub fn is_home() -> bool {
    remote_agents::local_mailbox().is_some()
}

pub async fn run(pool: Arc<PgPool>, wakeups: impl Stream<Item = ()>, fallback: Duration) {
    let Some((mailbox, node)) = remote_agents::local_mailbox() else {
        return;
    };
    tokio::pin!(wakeups);
    let reads = tokio::sync::Notify::new();
    let inbox = async {
        if mailbox.home_node != node {
            while wakeups.next().await.is_some() {
                reads.notify_one();
            }
            return futures::future::pending::<()>().await;
        }
        loop {
            match TcpListener::bind(mailbox.replies).await {
                Ok(listener) => tokio::select! {
                    _ = serve(pool.as_ref().clone(), mailbox.clone(), listener) => (),
                    _ = poll(&pool, mailbox, &mut wakeups, fallback, &reads) => (),
                },
                Err(_) => tracing::warn!("remote mailbox reply listener unavailable"),
            }
            tokio::time::sleep(BIND_RETRY).await;
        }
    };
    let grok = Mailbox {
        home_node: node.to_owned(),
        ..mailbox.clone()
    };
    tokio::select! {
        () = inbox => (),
        () = grokbot::poll(&pool, &grok, &reads, fallback), if mailbox.node("grokbot") == node => (),
    }
}
