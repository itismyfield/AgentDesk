use super::*;
use crate::services::process::{configure_child_process_group, output_within};
use std::io::Write;
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use store::MAX_REPLY_UTF16;
use tokio::time;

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

fn invocation(id: Uuid, agent: &str, question: Option<&Wake>) -> (Command, Option<String>) {
    let mut command = Command::new("grok");
    let prompt = question.map(|wake| {
        let text = &wake.text;
        let prefix = if wake.direct {
            "답은 Discord 채널에 그대로 올라간다. 첫 줄에 결론을 쓰고 짧은 문단과 목록으로 1,500자 안쪽으로 답한다. 표와 HTML은 쓰지 않는다.\n"
        } else {
            "찾기와 읽기만 한다. 주문, 메일이나 글 보내기, 게시, 설정 변경은 하지 않는다\n"
        };
        command.arg("send").stdin(Stdio::piped());
        format!(
            "{prefix}[request:{id}]\n답 본문은 UTF-16 {MAX_REPLY_UTF16}단위 이내로 쓰고 최종 답의 마지막 줄에만 [final:{id}] 를 적는다.\n{text}"
        )
    });
    if prompt.is_none() {
        command
            .args(["read", "--after", &id.to_string()])
            .stdin(Stdio::null());
    }
    command.args(["--agent", agent, "--json"]);
    (command, prompt)
}

async fn invoke(
    id: Uuid,
    agent: &str,
    question: Option<&Wake>,
    timeout: Duration,
) -> Result<Response, WakeResult> {
    let (command, prompt) = invocation(id, agent, question);
    let output = execute(command, prompt, timeout).await?;
    match output.status.code() {
        Some(0) => serde_json::from_slice(&output.stdout).map_err(|_| WakeResult::Unknown),
        Some(2) => Err(WakeResult::Rejected),
        _ => Err(WakeResult::Unknown),
    }
}

async fn execute(
    mut command: Command,
    prompt: Option<String>,
    timeout: Duration,
) -> Result<Output, WakeResult> {
    configure_child_process_group(&mut command);
    tokio::task::spawn_blocking(move || {
        std::thread::scope(|scope| {
            let mut child = command
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| WakeResult::Rejected)?;
            let writer = child
                .stdin
                .take()
                .zip(prompt)
                .map(|(mut input, text)| scope.spawn(move || input.write_all(text.as_bytes())));
            let output =
                output_within(child, timeout, "grok").map_err(|error| match error.kind() {
                    std::io::ErrorKind::TimedOut => WakeResult::Failed("grok_timeout"),
                    _ => WakeResult::Unknown,
                })?;
            if let Some(writer) = writer
                && !matches!(writer.join(), Ok(Ok(())))
            {
                return Err(WakeResult::Unknown);
            }
            Ok(output)
        })
    })
    .await
    .map_err(|_| WakeResult::Unknown)?
}

async fn send(wake: &Wake, agent: &str) -> WakeResult {
    let remaining = (wake.deadline_at - Utc::now()).to_std().unwrap_or_default();
    if remaining.is_zero() {
        return WakeResult::Rejected;
    }
    let timeout = remaining.min(Duration::from_secs(20));
    match invoke(wake.request_id, agent, Some(wake), timeout).await {
        Ok(Response::Accepted) => WakeResult::Accepted,
        Ok(Response::Busy) => WakeResult::Busy,
        Err(result) => result,
        _ => WakeResult::Unknown,
    }
}

async fn step(pool: &PgPool, mailbox: &Mailbox, agent: &str) -> Result<(), Error> {
    let id = sqlx::query_scalar::<_, Uuid>(
        "SELECT request_id FROM remote_agent_requests
         WHERE home_node=$1 AND mailbox=$2 AND service='grokbot' AND (caller_agent_id IS NOT NULL OR grok_agent IS NOT NULL)
           AND COALESCE(grok_agent,'뉴스견')=$3
           AND wake_started_at IS NOT NULL AND settled_at IS NULL AND deadline_at>statement_timestamp()
         ORDER BY deadline_at,request_id LIMIT 1",
    )
    .bind(&mailbox.home_node)
    .bind(store::endpoint(mailbox))
    .bind(agent)
    .fetch_optional(pool)
    .await?;
    let Some(request_id) = id else {
        let Some(wake) = store::begin_wake(pool, mailbox, Some(agent)).await?.pop() else {
            return Ok(());
        };
        let outcome = send(&wake, agent).await;
        store::finish_wake(pool, mailbox, wake.request_id, outcome).await?;
        return Ok(());
    };
    read(pool, mailbox, request_id, agent).await
}

async fn read(
    pool: &PgPool,
    mailbox: &Mailbox,
    request_id: Uuid,
    agent: &str,
) -> Result<(), Error> {
    let outcome = match invoke(request_id, agent, None, Duration::from_secs(15)).await {
        Err(failure @ WakeResult::Failed(_)) => failure,
        Ok(Response::Final { ref reply }) if reply.encode_utf16().count() > MAX_REPLY_UTF16 => {
            WakeResult::Failed("reply_too_long")
        }
        Ok(Response::Final { reply }) => {
            let answer = Reply {
                request_id,
                kind: Kind::GrokFinal,
                service: None,
                text: reply,
            };
            match store::receive(pool, mailbox, answer).await {
                Err(Error::InvalidInput) => WakeResult::Failed("reply_rejected"),
                result => return result,
            }
        }
        Ok(Response::Idle) => WakeResult::Accepted,
        Ok(Response::Progress | Response::Unmarked) => WakeResult::Progress,
        Ok(Response::Invalid) => WakeResult::Failed("reply_rejected"),
        _ => return Ok(()),
    };
    store::finish_wake(pool, mailbox, request_id, outcome).await
}

async fn late_reply(pool: &PgPool, mailbox: &Mailbox, cursor: &mut Uuid) -> Result<(), Error> {
    let next = sqlx::query_scalar::<_, Uuid>(
        "SELECT request_id FROM remote_agent_requests
         WHERE home_node=$1 AND mailbox=$2 AND service='grokbot' AND caller_agent_id IS NOT NULL
           AND wake_started_at IS NOT NULL AND state IN ('timed_out','delivery_unknown')
           AND settled_at>statement_timestamp()-INTERVAL '7 days' AND request_text IS NOT NULL
         ORDER BY request_id<=$3,request_id LIMIT 1",
    )
    .bind(&mailbox.home_node)
    .bind(store::endpoint(mailbox))
    .bind(*cursor)
    .fetch_optional(pool)
    .await?;
    if let Some(id) = next {
        *cursor = id;
        read(pool, mailbox, id, "뉴스견").await?;
    }
    Ok(())
}

pub(super) async fn poll(
    pool: &PgPool,
    mailbox: &Mailbox,
    reads: &tokio::sync::Notify,
    fallback: Duration,
) {
    let background = async {
        let mut cursor = Uuid::nil();
        let mut late = time::interval(fallback);
        late.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        loop {
            late.tick().await;
            if late_reply(pool, mailbox, &mut cursor).await.is_err() {
                tracing::warn!("grokbot late reply unavailable");
            }
        }
    };
    tokio::select! {
        () = background => (),
        () = notices(pool) => (),
        () = poll_agents(pool,mailbox,reads,fallback) => (),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Notice {
    pub(super) agent: String,
    pub(super) id: String,
    pub(super) timestamp_ms: i64,
    #[serde(flatten)]
    pub(super) body: Body,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Body {
    Text(String),
    Form(Form),
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Form {
    Widget,
    UserForm,
}

impl Body {
    fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Form(Form::Widget) => "선택·확인 양식: 개인 정보가 있어 앱에만 남겼어요",
            Self::Form(Form::UserForm) => "입력 양식: 개인 정보가 있어 앱에만 남겼어요",
        }
    }
}

pub(super) struct Feed {
    pub(super) agent: String,
    pub(super) scope: String,
    pub(super) target: remote_agents::Publication,
}

async fn read_notices(feeds: &[Feed]) -> (Vec<Notice>, bool) {
    let mut command = Command::new("grok");
    command.args(["notices", "--json"]).stdin(Stdio::null());
    for feed in feeds {
        command.args(["--agent", &feed.agent]);
    }
    let Ok(output) = execute(command, None, Duration::from_secs(45)).await else {
        return (Vec::new(), false);
    };
    match serde_json::from_slice(&output.stdout) {
        Ok(notices) => (notices, output.status.success()),
        Err(_) => (Vec::new(), false),
    }
}

pub(super) async fn publish_notices(
    pool: &PgPool,
    feeds: &[Feed],
    starts: &[DateTime<Utc>],
    notices: &[Notice],
    handled: &mut HashSet<Uuid>,
) -> Result<(), Error> {
    for (feed, start) in feeds.iter().zip(starts) {
        for notice in notices.iter().filter(|notice| notice.agent == feed.agent) {
            let text = notice.body.text();
            let key = format!("{}:{}", feed.scope, notice.id);
            let id = Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes());
            if notice.timestamp_ms < start.timestamp_millis()
                || matches!(text.trim(), "204" | "새 일 없음")
                || handled.contains(&id)
            {
                continue;
            }
            match store::publish(pool, &feed.scope, &feed.target, id, text).await {
                Ok(()) => (),
                Err(Error::Busy) => break,
                Err(Error::Storage) => return Err(Error::Storage),
                Err(_) => tracing::warn!("grokbot notice refused"),
            }
            handled.insert(id);
        }
    }
    Ok(())
}

async fn notices(pool: &PgPool) {
    let feeds: Vec<_> = remote_agents::grokbot_publications()
        .into_iter()
        .map(|(agent, scope, target)| Feed {
            agent: agent.to_owned(),
            scope,
            target,
        })
        .collect();
    let scopes: Vec<_> = feeds.iter().map(|feed| feed.scope.clone()).collect();
    let mut handled = HashSet::new();
    let mut failing = false;
    let mut minute = time::interval(Duration::from_secs(60));
    minute.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        minute.tick().await;
        let failed = match store::publication_starts(pool, &scopes).await {
            Ok(starts) if starts.is_empty() => return std::future::pending().await,
            Ok(starts) => {
                let (notices, complete) = read_notices(&feeds).await;
                let published =
                    publish_notices(pool, &feeds, &starts, &notices, &mut handled).await;
                !complete || published.is_err()
            }
            Err(_) => true,
        };
        if failed && !failing {
            tracing::warn!("grokbot notices unavailable");
        }
        failing = failed;
    }
}

async fn poll_agents(
    pool: &PgPool,
    mailbox: &Mailbox,
    reads: &tokio::sync::Notify,
    fallback: Duration,
) {
    use futures::{StreamExt, stream::FuturesUnordered};
    let mut tasks = FuturesUnordered::new();
    let mut active = HashSet::<String>::new();
    let mut next = time::Instant::now();
    let mut idle = false;
    loop {
        tokio::select! {
            Some(agent) = tasks.next(), if !tasks.is_empty() => {
                active.remove(&agent);
                continue;
            }
            _ = time::sleep_until(next) => (),
            _ = reads.notified(), if idle => (),
        }
        let agents = sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT COALESCE(grok_agent,'뉴스견') FROM remote_agent_requests
             WHERE home_node=$1 AND mailbox=$2 AND service='grokbot' AND settled_at IS NULL
               AND (caller_agent_id IS NOT NULL OR grok_agent IS NOT NULL) AND deadline_at>statement_timestamp()"
        ).bind(&mailbox.home_node).bind(store::endpoint(mailbox)).fetch_all(pool).await;
        idle = matches!(&agents, Ok(names) if names.is_empty());
        next = time::Instant::now()
            + if idle {
                fallback
            } else {
                Duration::from_secs(3)
            };
        let Ok(names) = agents else {
            tracing::warn!("grokbot mailbox unavailable");
            continue;
        };
        for name in names {
            if active.insert(name.clone()) {
                tasks.push(async move {
                    if step(pool, mailbox, &name).await.is_err() {
                        tracing::warn!("grokbot mailbox step unavailable");
                    }
                    name
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_agent_for_send_and_read_with_restrictions_only_on_calls() {
        let id = Uuid::new_v4();
        let args = |cmd: &Command| {
            cmd.get_args()
                .map(|s| s.to_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let direct = "답은 Discord 채널에 그대로 올라간다. 첫 줄에 결론을 쓰고 짧은 문단과 목록으로 1,500자 안쪽으로 답한다. 표와 HTML은 쓰지 않는다.";
        assert!(
            include_str!("../../../sidecars/remote-agent-mailbox/src/server.ts")
                .contains(&format!("const channelAnswer = '{direct}'"))
        );
        let restricted =
            "찾기와 읽기만 한다. 주문, 메일이나 글 보내기, 게시, 설정 변경은 하지 않는다";
        let mut wake = Wake {
            request_id: id,
            service: "grokbot".into(),
            text: format!("{restricted}\n{direct}"),
            direct: true,
            deadline_at: Utc::now(),
        };
        let (send, prompt) = invocation(id, "example", Some(&wake));
        let prompt = prompt.unwrap();
        assert_eq!(args(&send), ["send", "--agent", "example", "--json"]);
        assert!(prompt.starts_with(&format!("{direct}\n[request:{id}]")));
        assert!(prompt.contains(&format!("[final:{id}]")));
        assert!(prompt.ends_with(&wake.text));
        let (read, body) = invocation(id, "example", None);
        assert_eq!(
            args(&read),
            [
                "read",
                "--after",
                &id.to_string(),
                "--agent",
                "example",
                "--json"
            ]
        );
        assert!(body.is_none());
        wake.direct = false;
        let delegated = invocation(id, "example", Some(&wake)).1.unwrap();
        assert_eq!(
            delegated,
            format!("{restricted}\n{}", prompt.split_once('\n').unwrap().1)
        );
    }
}
