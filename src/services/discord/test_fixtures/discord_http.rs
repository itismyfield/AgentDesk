use axum::{Json, Router};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::{Method, StatusCode, Uri};
use axum::response::IntoResponse;
use poise::serenity_prelude::{Http, HttpBuilder};

pub async fn serve_recording_rest(app: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    use axum::http::header;
    use axum::middleware::{Next, from_fn};
    use tower::ServiceExt;

    const PROBE: &str = "Go-http-client/1.1";
    async fn discord_only(request: axum::extract::Request, next: Next) -> axum::response::Response {
        if request.method() == Method::GET
            && request.uri() == "/"
            && !request.headers().contains_key(header::AUTHORIZATION)
            && request
                .headers()
                .get(header::USER_AGENT)
                .is_some_and(|value| value == PROBE)
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        next.run(request).await
    }

    let app = app.layer(from_fn(discord_only));
    let probe = axum::http::Request::get("/")
        .header(header::USER_AGENT, PROBE)
        .body(axum::body::Body::empty())
        .unwrap();
    let rejected = app.clone().oneshot(probe).await.unwrap();
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, server)
}

pub type Answer = Arc<dyn Fn(&Method, &str) -> Option<(u16, serde_json::Value)> + Send + Sync>;

pub struct MockDiscord {
    pub http: Arc<Http>,
    pub port: u16,
    calls: Arc<Mutex<Vec<String>>>,
    requests: Arc<Mutex<Vec<String>>>,
    successful_requests: Arc<Mutex<Vec<String>>>,
    server: tokio::task::AbortHandle,
}

impl MockDiscord {
    pub async fn channel(channel: u64) -> Self {
        Self::channel_with_first_post_error(channel, false).await
    }

    pub async fn channel_with_first_post_error(channel: u64, reject: bool) -> Self {
        let next = std::sync::atomic::AtomicU64::new(channel + 10);
        let reject = std::sync::atomic::AtomicBool::new(reject);
        Self::start_with(Arc::new(move |method, _| {
            if method == Method::POST && reject.swap(false, Ordering::SeqCst) {
                return Some((
                    403,
                    serde_json::json!({"code":50013, "message":"Missing Permissions"}),
                ));
            }
            let body = if method == Method::GET {
                serde_json::json!({"id":channel.to_string(),"type":0,"name":"desk","guild_id":"12"})
            } else {
                message_json(
                    next.fetch_add(1, Ordering::SeqCst),
                    channel,
                    99,
                    "",
                    "2026-10-02T00:00:00+00:00",
                )
            };
            Some((200, body))
        }))
        .await
    }

    pub async fn start() -> Self {
        Self::start_with(Arc::new(|_: &Method, _: &str| None)).await
    }

    pub async fn start_with(answer: Answer) -> Self {
        Self::start_with_request(move |method, uri, _| {
            std::future::ready(answer(method, uri.path()))
        })
        .await
    }

    pub async fn start_with_query(answer: Answer) -> Self {
        Self::start_with_request(move |method, uri, _| {
            let target = uri
                .path_and_query()
                .map_or(uri.path(), |path| path.as_str());
            std::future::ready(answer(method, target))
        })
        .await
    }

    pub async fn start_with_request<F>(
        answer: impl Fn(&Method, &Uri, &[u8]) -> F + Clone + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Option<(u16, serde_json::Value)>> + Send + 'static,
    {
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let successful_requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded_successes = successful_requests.clone();
        let (recorded, recorded_requests) = (calls.clone(), requests.clone());
        let app = axum::Router::new().fallback(axum::routing::any(
            move |method: Method, uri: Uri, body: Bytes| {
                let (recorded, answer) = (recorded.clone(), answer.clone());
                let recorded_requests = recorded_requests.clone();
                let recorded_successes = recorded_successes.clone();
                async move {
                    recorded
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push(format!("{method} {}", uri.path()));
                    let request =
                        format!("{method} {} {}", uri.path(), String::from_utf8_lossy(&body));
                    recorded_requests
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push(request.clone());
                    let (status, body) = match answer(&method, &uri, &body).await {
                        Some(answer) => answer,
                        None if method == Method::DELETE => {
                            recorded_successes
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner())
                                .push(request);
                            return StatusCode::NO_CONTENT.into_response();
                        }
                        None => (
                            200,
                            message_json(900_001, 1, 1, "", "2026-10-02T00:00:00+00:00"),
                        ),
                    };
                    let status = StatusCode::from_u16(status).unwrap();
                    if status.is_success() {
                        recorded_successes
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .push(request);
                    }
                    (status, axum::Json(body)).into_response()
                }
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let http = HttpBuilder::new("test-token")
            .proxy(format!("http://127.0.0.1:{port}"))
            .ratelimiter_disabled(true)
            .build();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            http: Arc::new(http),
            port,
            calls,
            requests,
            successful_requests,
            server: server.abort_handle(),
        }
    }

    pub fn calls_for(&self, channel_id: u64) -> Vec<String> {
        let needle = format!("/channels/{channel_id}/");
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.contains(&needle))
            .cloned()
            .collect()
    }
}

impl MockDiscord {
    pub fn requests_for(&self, channel_id: u64) -> Vec<String> {
        let needle = format!("/channels/{channel_id}/");
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|r| r.contains(&needle))
            .cloned()
            .collect()
    }
}

impl MockDiscord {
    pub fn successful_requests_for(&self, channel_id: u64) -> Vec<String> {
        let needle = format!("/channels/{channel_id}/");
        self.successful_requests
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .filter(|request| request.contains(&needle))
            .cloned()
            .collect()
    }
}

impl MockDiscord {
    pub fn every_write(&self) -> Vec<String> {
        let mut requests = self.requests.lock().unwrap().clone();
        requests.retain(|request| !request.starts_with("GET "));
        requests
    }
}

impl Drop for MockDiscord {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub fn message_json(
    id: u64,
    channel_id: u64,
    author_id: u64,
    content: &str,
    timestamp: &str,
) -> serde_json::Value {
    serde_json::json!({
        "id": id.to_string(), "channel_id": channel_id.to_string(), "content": content,
        "author": {"id": author_id.to_string(), "username": "t", "discriminator": "0001", "avatar": null},
        "timestamp": timestamp, "edited_timestamp": null,
        "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
        "attachments": [], "embeds": [], "pinned": false, "type": 0
    })
}

pub async fn idle_recap(
    content: &str,
    with_button: bool,
) -> (Arc<Http>, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let deletes = Arc::new(AtomicUsize::new(0));
    let observed = deletes.clone();
    let content = content.to_owned();
    let app = Router::new().fallback(move |method: Method| {
        let observed = observed.clone();
        let content = content.clone();
        async move {
            if method == Method::DELETE {
                observed.fetch_add(1, Ordering::SeqCst);
                return StatusCode::NO_CONTENT.into_response();
            }
            assert_eq!(method, Method::GET, "cleanup must never create or edit a message");
            let components = if with_button {
                serde_json::json!([{"type":1,"components":[{"type":2,"style":2,"label":"새 세션 시작","custom_id":"idle_recap:clear:4242"}]}])
            } else { serde_json::json!([]) };
            Json(serde_json::json!({
                "id":"4242", "channel_id":"777", "content":content,
                "author":{"id":"1","username":"test","discriminator":"0001","avatar":null},
                "timestamp":"2026-09-27T00:00:00+00:00", "edited_timestamp":null,
                "tts":false, "mention_everyone":false, "mentions":[], "mention_roles":[],
                "attachments":[], "embeds":[], "pinned":false, "type":0,
                "components":components
            })).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (http, deletes, server)
}
