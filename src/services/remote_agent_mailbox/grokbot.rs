use super::*;
use futures::{StreamExt, stream};
use std::process::Stdio;
use std::time::Duration;
use tokio::{io::AsyncWriteExt, process::Command, time};

#[derive(serde::Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Response {
    Accepted,
    Missing,
    Progress,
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
        .args(["--agent", "AgentDesk", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| WakeResult::Rejected)?;
    if let Some(text) = question {
        let prompt = format!(
            "찾기와 읽기만 한다. 주문, 메일이나 글 보내기, 게시, 설정 변경은 하지 않는다\n[request:{id}]\n최종 답의 마지막 줄에만 [final:{id}] 를 적는다.\n{text}"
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

pub(super) async fn send(wake: &Wake, remaining: Duration) -> WakeResult {
    let send = invoke(wake.request_id, Some(&wake.text));
    match time::timeout(remaining.min(Duration::from_secs(20)), send).await {
        Ok(Ok(Response::Accepted)) => WakeResult::Accepted,
        Ok(Err(result)) => result,
        _ => WakeResult::Unknown,
    }
}

async fn read(pool: &PgPool, mailbox: &Mailbox, request_id: Uuid) -> Result<(), Error> {
    let result = time::timeout(Duration::from_secs(15), invoke(request_id, None)).await;
    let outcome = match result {
        Ok(Ok(Response::Final { reply })) => {
            let answer = Reply {
                request_id,
                kind: Kind::GrokFinal,
                text: reply,
            };
            return store::receive(pool, mailbox, answer).await;
        }
        Ok(Ok(Response::Progress)) => WakeResult::Accepted,
        Ok(Ok(Response::Unknown)) => WakeResult::AmbiguousReply,
        _ => return Ok(()),
    };
    store::finish_wake(pool, mailbox, request_id, outcome).await
}

pub(super) async fn poll(
    pool: &PgPool,
    mailbox: &Mailbox,
    reads: &tokio::sync::Notify,
    fallback: Duration,
) {
    loop {
        let pending = sqlx::query_scalar::<_, Uuid>(
            "SELECT request_id FROM remote_agent_requests
             WHERE home_node=$1 AND mailbox=$2 AND service='grokbot' AND caller_agent_id IS NOT NULL
               AND wake_started_at IS NOT NULL AND settled_at IS NULL AND deadline_at>statement_timestamp()
             ORDER BY deadline_at,request_id",
        )
        .bind(&mailbox.home_node)
        .bind(store::endpoint(mailbox))
        .fetch_all(pool)
        .await;
        match pending {
            Ok(ids) if ids.is_empty() => {
                tokio::select! {
                    _ = reads.notified() => (),
                    _ = time::sleep(fallback) => (),
                }
                continue;
            }
            Ok(ids) => {
                stream::iter(ids)
                    .for_each_concurrent(4, |id| async move {
                        if let Err(error) = read(pool, mailbox, id).await {
                            tracing::warn!(%error, %id, "grokbot reply unavailable");
                        }
                    })
                    .await
            }
            Err(_) => tracing::warn!("grokbot mailbox unavailable"),
        }
        time::sleep(Duration::from_secs(3)).await;
    }
}
