use std::collections::BTreeMap;
use std::future::poll_fn;
use std::task::Poll;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use super::super::{Action, Controller, Direction, Entry, Prefix, Record, output};
use super::RelayLaunch;
use crate::services::agy_acp::{
    model::ModelOptions,
    protocol,
    rpc::{self, Inbound},
    session_files,
    support::advertises_resume,
    wire,
};
use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::agy_delivery::TurnKey;

pub struct RecordedRequest<'a> {
    pub key: TurnKey,
    pub prompt: &'a str,
    pub system: Option<&'a str>,
    pub model: Option<&'a str>,
    pub resume: Option<&'a str>,
    pub cancel: Option<&'a CancelToken>,
    pub budget: Duration,
}

pub trait RecordedObserver: Send {
    fn bind(&mut self, session: &str) -> impl Future<Output = Result<(), String>> + Send;
    fn observed(
        &mut self,
        prompt: &output::RecordedPrompt,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

pub async fn prompt_recorded(
    launch: &RelayLaunch,
    request: RecordedRequest<'_>,
    authority: (&OwnershipGate, u64),
    observer: &mut impl RecordedObserver,
) -> Result<(), String> {
    if request.key.destination.get() != launch.header().destination || request.key.nonce.is_nil() {
        return Err("agy recorded turn differs from the approved destination".into());
    }
    let deadline = Instant::now() + request.budget;
    let update = authority.0.subscribe();
    if update.borrow().epoch() != Some(authority.1) {
        return Err("agy recorded turn authority changed".into());
    }
    let mut update = update;
    tokio::select! {
        biased;
        result = update.changed() => {
            result.map_err(|error| error.to_string())?;
            Err("agy recorded turn authority changed".into())
        }
        result = tokio::time::timeout_at(deadline,drive(launch,request,authority,observer)) => {
            result.map_err(|_| "agy recorded turn awaits custody recovery".to_owned())?
        }
    }
}

async fn drive(
    launch: &RelayLaunch,
    request: RecordedRequest<'_>,
    authority: (&OwnershipGate, u64),
    observer: &mut impl RecordedObserver,
) -> Result<(), String> {
    let error = |error: std::io::Error| error.to_string();
    let controller = launch
        .attach(Duration::from_secs(10))
        .await
        .map_err(error)?;
    let mut driver = Driver {
        controller,
        prefix: Prefix::open(launch.dir(), launch.header()).map_err(error)?,
        next_id: 0,
        session: None,
        cancel: request.cancel,
        authority,
    };
    let cwd = launch
        .cwd()
        .to_str()
        .ok_or("agy working directory is not UTF-8")?;
    let system = request.system.filter(|system| !system.is_empty());
    let (id, append, mut models) = if launch.reattached() {
        let id = request.resume.ok_or("agy resident selector is missing")?;
        let (last_id, models) =
            recorded_setup(&mut driver.prefix, driver.controller.barrier().end, id)?;
        driver.next_id = last_id;
        (id.to_owned(), None, models)
    } else {
        let init = driver.call("initialize", wire::initialize_params()).await?;
        let capabilities = wire::parse_initialize(&init)?;
        let append = system.filter(|_| capabilities.system_prompt_append);
        let (id, result) = if let Some(selector) = request.resume {
            if !session_files::is_native_session_id(selector) || !advertises_resume(&init) {
                return Err("agy cannot resume the recorded selector".into());
            }
            let result = driver
                .call(
                    "session/resume",
                    protocol::resume_session_params(selector, cwd, append),
                )
                .await?;
            protocol::parse_resume(&result)?;
            (selector.to_owned(), result)
        } else {
            let result = driver
                .call("session/new", wire::new_session_params(cwd, append))
                .await?;
            (wire::parse_session_id(&result)?, result)
        };
        let mut models = ModelOptions::default();
        models.update(&result);
        (id, append, models)
    };
    if !session_files::is_native_session_id(&id) {
        return Err("agy returned no durable native selector".into());
    }
    driver.session = Some(id.clone());
    if let Some(params) = models.selection(&id, request.model)? {
        let selected = driver.call("session/set_config_option", params).await?;
        if !models.update(&selected) || !request.model.is_some_and(|model| models.applied(model)) {
            return Err("agy did not confirm the recorded model".into());
        }
    }
    observer.bind(&id).await?;
    if cancel_requested(request.cancel) {
        return Err("agy prompt was cancelled before admission".into());
    }

    let text = match (system, append) {
        (Some(system), None) => crate::services::stream_json_cli::dialects::agy::compose_envelope(
            system,
            request.prompt,
        ),
        _ => request.prompt.to_owned(),
    };
    let prompt_id = driver.next_id + 1;
    let message = rpc::request(prompt_id, "session/prompt", wire::prompt_params(&id, &text));
    let admitted = driver
        .controller
        .intent(output::prompt_intent(request.key))
        .await
        .map_err(error)?;
    driver
        .send(
            output::prompt_action(request.key),
            admitted.start,
            Direction::Request,
            message,
        )
        .await?;
    let mut responded = false;
    loop {
        if let Some(frame) = driver.next().await? {
            match frame {
                Inbound::Response { id, .. } if id == prompt_id => {
                    responded = true;
                }
                _ => {}
            }
        }
        let (dir, header, key) = (
            launch.dir().to_owned(),
            launch.header().clone(),
            request.key,
        );
        let output =
            tokio::task::spawn_blocking(move || output::recorded_prompt(&dir, &header, key))
                .await
                .map_err(|error| error.to_string())?
                .map_err(error)?;
        if let Some(output) = &output {
            observer.observed(output).await?;
            if responded && output.terminal.is_some() {
                return Ok(());
            }
        }
    }
}

fn recorded_setup(
    prefix: &mut Prefix,
    end: u64,
    session: &str,
) -> Result<(u64, ModelOptions), String> {
    use super::super::idle::Activity;
    let now = std::time::Instant::now();
    let mut activity = Activity::new(now);
    let mut pending = BTreeMap::new();
    let mut last_id = 0;
    let mut initialized = false;
    let mut established = false;
    let mut models = ModelOptions::default();
    while let Some(entry) = prefix.next_until(end).map_err(|error| error.to_string())? {
        activity.record(&entry.record, entry.span.start, now);
        match entry.record {
            Record::Accepted { action, .. } if action.direction == Direction::Request => {
                let Some(Inbound::Request { id, method, params }) = rpc::parse(&action.raw) else {
                    return Err("agy resident request is unreadable".into());
                };
                let id = id
                    .as_u64()
                    .filter(|id| *id > last_id && *id < (1_u64 << 53) - 32)
                    .ok_or("agy resident request ids changed")?;
                pending.insert(id, (method, params));
                last_id = id;
            }
            Record::Inbound { raw } => match rpc::parse(&raw) {
                Some(Inbound::Response { id, outcome }) => {
                    let Some((method, params)) = pending.remove(&id) else {
                        continue;
                    };
                    let Ok(reply) = outcome else { continue };
                    match method.as_str() {
                        "initialize" => {
                            wire::parse_initialize(&reply)?;
                            initialized = true;
                        }
                        "session/new" if reply["sessionId"] == session => {
                            established = true;
                            models.update(&reply);
                        }
                        "session/resume" if params["sessionId"] == session => {
                            protocol::parse_resume(&reply)?;
                            established = true;
                            models.update(&reply);
                        }
                        "session/set_config_option"
                            if established && params["sessionId"] == session =>
                        {
                            models.update(&reply);
                        }
                        _ => {}
                    }
                }
                Some(Inbound::Notification { method, params })
                    if established && method == "session/update" =>
                {
                    if let Some(wire::SessionUpdate::Config(data)) =
                        wire::session_update(&params, session)
                    {
                        models.update(data);
                    }
                }
                _ => {}
            },
            Record::Seal | Record::Exit { .. } => {
                return Err("agy resident relay already ended".into());
            }
            _ => {}
        }
    }
    if initialized && established && pending.is_empty() && activity.quiet() {
        Ok((last_id, models))
    } else {
        Err("agy resident relay has no settled matching selector".into())
    }
}

struct Driver<'a> {
    controller: Controller,
    prefix: Prefix,
    next_id: u64,
    session: Option<String>,
    cancel: Option<&'a CancelToken>,
    authority: (&'a OwnershipGate, u64),
}

impl Driver<'_> {
    async fn send(
        &mut self,
        key: String,
        cause: u64,
        direction: Direction,
        message: Value,
    ) -> Result<(), String> {
        let mut raw = serde_json::to_vec(&message).map_err(|error| error.to_string())?;
        raw.push(b'\n');
        let (gate, epoch) = self.authority;
        let action = Action {
            key,
            cause,
            members: Vec::new(),
            direction,
            rpc_id: message.get("id").cloned(),
            raw,
        };
        let mut accept = std::pin::pin!(self.controller.accept(action));
        poll_fn(|cx| {
            gate.admit(|now| {
                if now == epoch {
                    accept
                        .as_mut()
                        .poll(cx)
                        .map(|result| result.map(|_| ()).map_err(|error| error.to_string()))
                } else {
                    Poll::Ready(Err("agy recorded action is fenced".into()))
                }
            })
            .unwrap_or_else(|| Poll::Ready(Err("agy recorded action has no authority".into())))
        })
        .await
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        if cancel_requested(self.cancel) {
            return Err("agy cancelled during setup".into());
        }
        self.next_id += 1;
        let id = self.next_id;
        let intent = self
            .controller
            .intent(json!({"kind":"recorded_setup", "id":id, "method":method}))
            .await
            .map_err(|error| error.to_string())?;
        self.send(
            format!("setup:{id}"),
            intent.start,
            Direction::Request,
            rpc::request(id, method, params),
        )
        .await?;
        loop {
            if let Some(Inbound::Response {
                id: response,
                outcome,
            }) = self.next().await?
                && response == id
            {
                return outcome.map_err(|error| rpc::rpc_message(&error, method));
            }
        }
    }

    async fn next(&mut self) -> Result<Option<Inbound>, String> {
        let error = |error: std::io::Error| error.to_string();
        let mut end = self.prefix.durable_end().map_err(error)?;
        if self.prefix.position() == end {
            end = self.controller.after(end).await.map_err(error)?;
        }
        match self.prefix.next_until(end).map_err(error)? {
            Some(Entry {
                span,
                record: Record::Inbound { raw },
            }) => {
                let inbound = rpc::parse(&raw);
                if let Some(Inbound::Request { id, method, params }) = &inbound {
                    let reply = if method == "session/request_permission" {
                        let authorised = self
                            .session
                            .as_deref()
                            .is_some_and(|session| params["sessionId"] == session)
                            && !cancel_requested(self.cancel);
                        rpc::response(id, wire::permission_outcome(params, !authorised))
                    } else {
                        rpc::error_response(id, rpc::METHOD_NOT_FOUND, "not supported by AgentDesk")
                    };
                    self.send(
                        format!("reply:{}", span.start),
                        span.start,
                        Direction::Response,
                        reply,
                    )
                    .await?;
                    return Ok(None);
                }
                Ok(inbound)
            }
            Some(Entry {
                record: Record::Exit { .. } | Record::Seal,
                ..
            }) => Err("recorded ACP exited before its prompt settled".into()),
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, test_support::owner};
    use crate::services::agy_acp::plan::{ExecutionPlan, RecordedStdio};
    use crate::services::agy_acp::relay::{Header, Relay};
    use crate::services::herdr_launch::HerdrLaunchEndpoint;
    use crate::services::session_host::ServerWitness;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use std::num::NonZeroU64;
    use std::process::Stdio;
    use uuid::Uuid;

    #[derive(Default)]
    struct Observation {
        bound: Option<String>,
        terminal: Option<String>,
    }

    impl RecordedObserver for Observation {
        async fn bind(&mut self, session: &str) -> Result<(), String> {
            self.bound = Some(session.into());
            Ok(())
        }

        async fn observed(&mut self, prompt: &output::RecordedPrompt) -> Result<(), String> {
            if prompt.terminal.is_some() {
                self.terminal = Some(prompt.output.body.clone());
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn approved_execution_uses_recorded_provider_pipes_and_seals_one_prompt() {
        await_within(
            async {
                let root = tempfile::tempdir_in("/tmp").unwrap();
                let launch = crate::services::agy_acp::fake_agent::fake_launch(root.path(), "uuid");
                let plan = RecordedStdio {
                    endpoint: HerdrLaunchEndpoint {
                        execution_node: "test".into(),
                        config_key: "fixture".into(),
                        socket_addr: "/tmp/herdr-test.sock".into(),
                        herdr_session: "fixture".into(),
                    },
                    owner: HostedOwner {
                        provider: "antigravity".into(),
                        ..owner("41")
                    },
                    identity: SessionIdentityKind::DiscordChannel,
                    execution_nonce: Uuid::new_v4(),
                    witness: ServerWitness::for_test(1),
                };
                assert!(
                    ExecutionPlan::select(false, true, Some(plan.clone()))
                        .recorded
                        .is_none()
                );
                let approved = ExecutionPlan::select(true, true, Some(plan))
                    .recorded
                    .unwrap();
                let header = Header::new(41, approved.execution_nonce, "fixture".into());
                let dir = root.path().join("relay");
                let relay = Relay::create(&dir, header.clone()).unwrap();
                let child = tokio::process::Command::new(&launch.program)
                    .args(&launch.args)
                    .current_dir(root.path())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()
                    .unwrap();
                let running = tokio::spawn(relay.run(child));
                let mut approved = RelayLaunch {
                    plan: approved,
                    header,
                    dir,
                    cwd: root.path().to_owned(),
                    command: "fixture".into(),
                };
                let key = TurnKey {
                    destination: NonZeroU64::new(41).unwrap(),
                    id: NonZeroU64::new(19).unwrap(),
                    nonce: Uuid::new_v4(),
                };
                let request = || RecordedRequest {
                    key,
                    prompt: "original",
                    system: None,
                    model: None,
                    resume: None,
                    cancel: None,
                    budget: WAIT_CAP,
                };
                let gate = OwnershipGate::default();
                let epoch = gate.acquired();
                let mut observed = Observation::default();
                prompt_recorded(&approved, request(), (&gate, epoch), &mut observed)
                    .await
                    .unwrap();
                let prompt = output::recorded_prompt(approved.dir(), approved.header(), key)
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    observed.bound.as_deref(),
                    Some(prompt.conversation.to_string().as_str())
                );
                assert_eq!(observed.terminal.as_deref(), Some("hello"));
                gate.lost();
                assert!(
                    prompt_recorded(&approved, request(), (&gate, epoch), &mut observed)
                        .await
                        .is_err()
                );
                approved.command.clear();
                let renewed = gate.acquired();
                let second = TurnKey {
                    id: NonZeroU64::new(20).unwrap(),
                    nonce: Uuid::new_v4(),
                    ..key
                };
                let selector = prompt.conversation.to_string();
                prompt_recorded(
                    &approved,
                    RecordedRequest {
                        key: second,
                        resume: Some(&selector),
                        ..request()
                    },
                    (&gate, renewed),
                    &mut observed,
                )
                .await
                .unwrap();
                let second_prompt =
                    output::recorded_prompt(approved.dir(), approved.header(), second)
                        .unwrap()
                        .unwrap();
                assert_eq!(second_prompt.conversation, prompt.conversation);
                assert_eq!(second_prompt.output.body, "hello");
                assert!(second_prompt.start > prompt.start);
                let recorded = std::fs::read_to_string(root.path().join("uuid.log")).unwrap();
                assert_eq!(
                    recorded
                        .lines()
                        .filter(|line| line.contains("\"method\":\"session/prompt\""))
                        .count(),
                    2
                );
                for method in ["initialize", "session/new"] {
                    assert_eq!(
                        recorded
                            .lines()
                            .filter(|line| line.contains(&format!("\"method\":\"{method}\"")))
                            .count(),
                        1
                    );
                }
                running.abort();
                assert!(running.await.unwrap_err().is_cancelled());
            },
            WAIT_CAP,
        )
        .await;
    }
}
