use super::*;
use std::process::Stdio;
use std::time::Duration;
use store::MAX_REPLY_UTF16;
use tokio::{io::AsyncWriteExt, process::Command, time};

#[derive(serde::Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Response {
    Accepted,
    Busy,
    Missing,
    Idle,
    Progress,
    Unmarked,
    Invalid,
    Final { reply: String },
    Unknown,
}

async fn invoke(id: Uuid, question: Option<&str>) -> Result<Response, WakeResult> {
    let mut command = Command::new("grok");
    if question.is_some() {
        command.arg("send").stdin(Stdio::piped());
    } else {
        command
            .args(["read", "--after", &id.to_string()])
            .stdin(Stdio::null());
    }
    let mut child = command
        .args(["--agent", "뉴스견", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| WakeResult::Rejected)?;
    if let Some(text) = question {
        let prompt = format!(
            "찾기와 읽기만 한다. 주문, 메일이나 글 보내기, 게시, 설정 변경은 하지 않는다\n[request:{id}]\n답 본문은 UTF-16 {MAX_REPLY_UTF16}단위 이내로 쓰고 최종 답의 마지막 줄에만 [final:{id}] 를 적는다.\n{text}"
        );
        child
            .stdin
            .take()
            .ok_or(WakeResult::Unknown)?
            .write_all(prompt.as_bytes())
            .await
            .map_err(|_| WakeResult::Unknown)?;
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|_| WakeResult::Unknown)?;
    match output.status.code() {
        Some(0) => serde_json::from_slice(&output.stdout).map_err(|_| WakeResult::Unknown),
        Some(2) => Err(WakeResult::Rejected),
        _ => Err(WakeResult::Unknown),
    }
}

async fn send(wake: &Wake) -> WakeResult {
    let remaining = (wake.deadline_at - Utc::now()).to_std().unwrap_or_default();
    if remaining.is_zero() {
        return WakeResult::Rejected;
    }
    let send = invoke(wake.request_id, Some(&wake.text));
    match time::timeout(remaining.min(Duration::from_secs(20)), send).await {
        Ok(Ok(Response::Accepted)) => WakeResult::Accepted,
        Ok(Ok(Response::Busy)) => WakeResult::Busy,
        Ok(Err(result)) => result,
        _ => WakeResult::Unknown,
    }
}

async fn step(pool: &PgPool, mailbox: &Mailbox) -> Result<bool, Error> {
    let id = sqlx::query_scalar::<_, Uuid>(
        "SELECT request_id FROM remote_agent_requests
         WHERE home_node=$1 AND mailbox=$2 AND service='grokbot' AND caller_agent_id IS NOT NULL
           AND wake_started_at IS NOT NULL AND settled_at IS NULL AND deadline_at>statement_timestamp()
         ORDER BY deadline_at,request_id LIMIT 1",
    )
    .bind(&mailbox.home_node)
    .bind(store::endpoint(mailbox))
    .fetch_optional(pool)
    .await?;
    let Some(request_id) = id else {
        let Some(wake) = store::begin_wake(pool, mailbox, true).await?.pop() else {
            return Ok(false);
        };
        let outcome = send(&wake).await;
        store::finish_wake(pool, mailbox, wake.request_id, outcome).await?;
        return Ok(true);
    };
    read(pool, mailbox, request_id).await?;
    Ok(true)
}

async fn read(pool: &PgPool, mailbox: &Mailbox, request_id: Uuid) -> Result<(), Error> {
    let result = time::timeout(Duration::from_secs(15), invoke(request_id, None)).await;
    let outcome = match result {
        Ok(Ok(Response::Final { ref reply })) if reply.encode_utf16().count() > MAX_REPLY_UTF16 => {
            WakeResult::InvalidReply("reply_too_long")
        }
        Ok(Ok(Response::Final { reply })) => {
            let answer = Reply {
                request_id,
                kind: Kind::GrokFinal,
                text: reply,
            };
            match store::receive(pool, mailbox, answer).await {
                Err(Error::InvalidInput) => WakeResult::InvalidReply("reply_rejected"),
                result => return result,
            }
        }
        Ok(Ok(Response::Idle)) => WakeResult::Accepted,
        Ok(Ok(Response::Progress | Response::Unmarked)) => WakeResult::Progress,
        Ok(Ok(Response::Invalid)) => WakeResult::InvalidReply("reply_rejected"),
        _ => return Ok(()),
    };
    store::finish_wake(pool, mailbox, request_id, outcome).await
}

pub(super) async fn late_replies(pool: &PgPool, mailbox: &Mailbox, fallback: Duration) {
    let mut cursor = Uuid::nil();
    loop {
        let next = sqlx::query_scalar::<_, Uuid>(
            "SELECT request_id FROM remote_agent_requests
             WHERE home_node=$1 AND mailbox=$2 AND service='grokbot' AND caller_agent_id IS NOT NULL
               AND wake_started_at IS NOT NULL AND state IN ('timed_out','delivery_unknown')
               AND settled_at>statement_timestamp()-INTERVAL '7 days' AND request_text IS NOT NULL
             ORDER BY request_id<=$3,request_id LIMIT 1",
        )
        .bind(&mailbox.home_node)
        .bind(store::endpoint(mailbox))
        .bind(cursor)
        .fetch_optional(pool)
        .await;
        match next {
            Ok(Some(id)) => {
                cursor = id;
                if read(pool, mailbox, id).await.is_err() {
                    tracing::warn!("grokbot late reply unavailable");
                }
            }
            Ok(None) => (),
            Err(_) => tracing::warn!("grokbot mailbox unavailable"),
        }
        time::sleep(fallback).await;
    }
}

pub(super) async fn poll(
    pool: &PgPool,
    mailbox: &Mailbox,
    reads: &tokio::sync::Notify,
    fallback: Duration,
) {
    loop {
        match step(pool, mailbox).await {
            Ok(false) => {
                tokio::select! {
                    _ = reads.notified() => (),
                    _ = time::sleep(fallback) => (),
                }
                continue;
            }
            Ok(true) => (),
            Err(_) => tracing::warn!("grokbot mailbox unavailable"),
        }
        time::sleep(Duration::from_secs(3)).await;
    }
}
