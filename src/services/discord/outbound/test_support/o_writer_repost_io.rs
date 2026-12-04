//! Scripted Discord HTTP endpoint the re-post and raw-output tests answer with.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use poise::serenity_prelude as serenity;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

use crate::services::tui_o::repost::io::RepostHttp;

pub const CHANNEL: u64 = 63250101;

/// Each request the mock answered: its path and body.
type Seen = Arc<StdMutex<Vec<(String, Vec<u8>)>>>;

pub enum Reply {
    Raw(String),
    /// Closes the connection without answering.
    Drop,
    /// Holds the connection open without answering.
    Stall,
}

pub fn reply(status: &str, headers: &[(&str, &str)], body: &str) -> Reply {
    let mut raw = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    raw.push_str("\r\n");
    raw.push_str(body);
    Reply::Raw(raw)
}

pub struct Mock {
    pub base: String,
    pub(super) seen: Seen,
    // Read only by the unix-gated local retry test.
    #[cfg(unix)]
    pub probes: Arc<AtomicUsize>,
}

impl Mock {
    pub async fn start(replies: Vec<Reply>) -> Self {
        Self::start_with_stall_notice(replies, None).await
    }

    pub async fn start_with_stall_notice(
        replies: Vec<Reply>,
        stalled: Option<Arc<Notify>>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen: Seen = Arc::default();
        let mut replies = VecDeque::from(replies);
        let log = Arc::clone(&seen);
        let probes = Arc::new(AtomicUsize::new(0));
        let ignored = Arc::clone(&probes);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let Some(request) = read_request(&mut socket).await else {
                    continue;
                };
                // Local port probes must not consume scripted Discord replies.
                if request.0 == "/" {
                    ignored.fetch_add(1, Ordering::SeqCst);
                    let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
                    continue;
                }
                log.lock().unwrap().push(request);
                match replies
                    .pop_front()
                    .unwrap_or_else(|| reply("500 X", &[], ""))
                {
                    Reply::Raw(raw) => {
                        let _ = socket.write_all(raw.as_bytes()).await;
                    }
                    Reply::Drop => drop(socket),
                    Reply::Stall => {
                        if let Some(stalled) = &stalled {
                            stalled.notify_one();
                        }
                        tokio::spawn(async move {
                            std::future::pending::<()>().await;
                            drop(socket);
                        });
                    }
                }
            }
        });
        Self {
            base,
            seen,
            #[cfg(unix)]
            probes,
        }
    }

    pub fn requests(&self) -> Vec<(String, Vec<u8>)> {
        self.seen.lock().unwrap().clone()
    }

    pub fn port(&self) -> RepostHttp {
        RepostHttp::at(
            Arc::new(serenity::Http::new("test-token")),
            self.base.clone(),
        )
        .unwrap()
    }
}

async fn read_request(socket: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let n = socket.read(&mut chunk).await.ok().filter(|n| *n > 0)?;
        buf.extend_from_slice(&chunk[..n]);
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let path = head.split_whitespace().nth(1)?.to_owned();
    let len = head
        .lines()
        .find_map(|line| {
            let line = line.to_ascii_lowercase();
            line.strip_prefix("content-length:")?.trim().parse().ok()
        })
        .unwrap_or(0);
    while buf.len() < head_end + len {
        let n = socket.read(&mut chunk).await.ok().filter(|n| *n > 0)?;
        buf.extend_from_slice(&chunk[..n]);
    }
    Some((path, buf[head_end..head_end + len].to_vec()))
}
