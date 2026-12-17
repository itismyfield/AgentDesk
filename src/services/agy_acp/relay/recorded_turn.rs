#[path = "recorded_restore.rs"]
mod restore;

use std::collections::{BTreeMap, BTreeSet};
use std::future::{pending, poll_fn};
use std::path::Path;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use super::super::{
    Action, Controller, Direction, Entry, Header, Prefix, Record, output, transport::PromptControl,
};
use super::RelayLaunch;
use crate::services::agy_acp::{
    model::ModelOptions,
    protocol,
    recorded_steering::SteeringSeat,
    rpc::{self, Inbound},
    session_files, wire,
};
use crate::services::provider::{CancelSource, CancelToken, cancel_requested};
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
    fn steering_enabled(&self) -> bool {
        false
    }
    fn steering_cancel(&self) -> Option<std::sync::Arc<CancelToken>> {
        None
    }

    fn reject_selector(
        &mut self,
        rejected: &str,
    ) -> impl Future<Output = Result<(), String>> + Send;
    fn bind(&mut self, session: &str) -> impl Future<Output = Result<(), String>> + Send;
    fn observed(
        &mut self,
        prompt: &output::RecordedPrompt,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

#[derive(Debug)]
pub enum PromptFailure {
    Unsent(String),
    Held(String),
}

pub async fn prompt_recorded(
    launch: &RelayLaunch,
    request: RecordedRequest<'_>,
    authority: (&OwnershipGate, u64),
    observer: &mut impl RecordedObserver,
) -> Result<(), PromptFailure> {
    if request.key.destination.get() != launch.header().destination || request.key.nonce.is_nil() {
        return Err(PromptFailure::Unsent(
            "agy recorded turn differs from the approved destination".into(),
        ));
    }
    let deadline = Instant::now() + request.budget;
    let mut update = authority.0.subscribe();
    if update.borrow().epoch() != Some(authority.1) {
        return Err(PromptFailure::Unsent(
            "agy recorded turn authority changed".into(),
        ));
    }
    let mut handed_off = false;
    let result = tokio::select! {
        biased;
        _ = update.changed() => Err("agy recorded turn authority changed".into()),
        result = tokio::time::timeout_at(deadline, drive(launch, request, authority, observer, &mut handed_off)) => {
            result.unwrap_or_else(|_| Err("agy recorded turn awaits custody recovery".into()))
        }
    };
    result.map_err(|error| {
        if handed_off {
            PromptFailure::Held(error)
        } else {
            PromptFailure::Unsent(error)
        }
    })
}

async fn drive(
    launch: &RelayLaunch,
    request: RecordedRequest<'_>,
    authority: (&OwnershipGate, u64),
    observer: &mut impl RecordedObserver,
    handed_off: &mut bool,
) -> Result<(), String> {
    let error = |error: std::io::Error| error.to_string();
    let controller = launch
        .attach_for_turn(Duration::from_secs(10), observer.steering_enabled())
        .await
        .map_err(error)?;
    let mut driver = Driver {
        controller,
        prefix: Prefix::open(launch.dir(), launch.header()).map_err(error)?,
        next_id: 0,
        session: None,
        cancelling: false,
        cancel: request.cancel,
        authority,
    };
    let cwd = launch
        .cwd()
        .to_str()
        .ok_or("agy working directory is not UTF-8")?;
    let system = request.system.filter(|system| !system.is_empty());
    let setup = if launch.reattached() {
        recorded_setup(
            &mut driver.prefix,
            driver.controller.barrier().end,
            request.resume,
        )?
    } else {
        ResidentSetup::default()
    };
    driver.next_id = setup.last_id;
    let mut selected = request.resume;
    if let Some(old) = selected.filter(|id| setup.rejected.contains(*id)) {
        observer.reject_selector(old).await?;
        selected = None;
    }
    let (id, append, mut models, context_lost) = if let Some(id) = setup.session {
        (id, None, setup.models, setup.context_lost)
    } else {
        let init = match setup.initialized {
            Some(init) => init,
            None => driver.call("initialize", wire::initialize_params()).await?,
        };
        let capabilities = wire::parse_initialize(&init)?;
        let append = system.filter(|_| capabilities.system_prompt_append);
        let (id, result, context_lost) = restore::open(
            &mut driver,
            observer,
            selected,
            &init,
            capabilities.version.as_deref(),
            cwd,
            append,
        )
        .await?;
        let mut models = ModelOptions::default();
        models.update(&result);
        (id, append, models, context_lost || setup.context_lost)
    };
    if setup.rejected.contains(&id) {
        return Err("agy fresh session returned the rejected selector".into());
    }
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
    if context_lost {
        driver
            .controller
            .intent(output::context_loss_intent(request.key))
            .await
            .map_err(error)?;
    }
    let prompt_id = driver.next_id + 1;
    let message = rpc::request(prompt_id, "session/prompt", wire::prompt_params(&id, &text));
    let admitted = driver
        .controller
        .intent(output::prompt_intent(request.key))
        .await
        .map_err(error)?;
    let control = driver.controller.prompt_control(
        launch.header(),
        prompt_id,
        output::prompt_action(request.key),
    );
    let relay = (launch.dir(), launch.header(), request.key);
    let forward = async {
        driver
            .send(
                output::prompt_action(request.key),
                admitted.start,
                Direction::Request,
                message,
                Some(handed_off),
            )
            .await?;
        let seat = driver.controller.steering_epoch().map(|epoch| {
            SteeringSeat::register(
                relay.0,
                relay.1,
                relay.2,
                epoch,
                authority.1,
                observer.steering_cancel(),
            )
        });
        loop {
            if let Some(mut prompt) = driver.next_prompt(relay).await? {
                if prompt.terminal.is_some()
                    && let Some(seat) = &seat
                {
                    let mut open = seat.closing().await;
                    prompt = read_prompt(relay)
                        .await?
                        .ok_or("agy foreground receipt changed")?;
                    if prompt.terminal.is_some() {
                        *open = false;
                    }
                }
                observer.observed(&prompt).await?;
                if prompt.terminal.is_some() {
                    return Ok(());
                }
            }
        }
    };
    drive_with_cancel(relay, &control, request.cancel, authority, forward).await
}

type Source<'a> = (&'a Path, &'a Header, TurnKey);
type Authority<'a> = (&'a OwnershipGate, u64);

async fn read_prompt(
    (dir, header, key): Source<'_>,
) -> Result<Option<output::RecordedPrompt>, String> {
    let (dir, header) = (dir.to_owned(), header.clone());
    tokio::task::spawn_blocking(move || output::recorded_prompt(&dir, &header, key))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

fn cancel_kind(token: &CancelToken) -> Option<bool> {
    if !cancel_requested(Some(token)) || token.is_completion_cleanup() {
        return None;
    }
    Some(
        token.termination_requested()
            || matches!(
                token.cancel_source_kind(),
                Some(CancelSource::SessionTeardown | CancelSource::WatchdogTimeout)
            ),
    )
}

async fn send_stop(
    dir: &Path,
    control: &PromptControl,
    force: bool,
    (gate, epoch): Authority<'_>,
) -> Result<bool, String> {
    let mut stop = std::pin::pin!(control.stop(dir, force));
    poll_fn(|cx| {
        gate.admit(|current| {
            if current == epoch {
                stop.as_mut()
                    .poll(cx)
                    .map(|result| result.map_err(|error| error.to_string()))
            } else {
                Poll::Ready(Err("agy recorded cancellation is fenced".into()))
            }
        })
        .unwrap_or(Poll::Ready(Err(
            "agy recorded cancellation has no authority".into(),
        )))
    })
    .await
}

async fn watch_cancel(
    dir: &Path,
    control: &PromptControl,
    cancel: Option<&CancelToken>,
    authority: Authority<'_>,
    forced: &mut bool,
) -> Result<(), String> {
    let Some(token) = cancel else {
        return pending().await;
    };
    let mut poll = tokio::time::interval(crate::services::process::stream_child::EXIT_POLL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut sent = None;
    loop {
        poll.tick().await;
        if let Some(force) = cancel_kind(token)
            && sent < Some(force)
            && send_stop(dir, control, force, authority).await?
        {
            sent = Some(force);
            *forced = force;
        }
    }
}

async fn drive_with_cancel<T>(
    (dir, _, key): Source<'_>,
    control: &PromptControl,
    cancel: Option<&CancelToken>,
    authority: Authority<'_>,
    forward: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::pin!(forward);
    let mut forced = false;
    let result = tokio::select! {
        biased;
        stop = watch_cancel(dir, control, cancel, authority, &mut forced) => {
            if let Err(error) = stop {
                tracing::warn!(channel = key.destination.get(), %error, "agy recorded stop awaits custody");
            }
            forward.as_mut().await
        }
        result = forward.as_mut() => result,
    };
    if result.is_ok()
        && !forced
        && cancel.is_some_and(|token| cancel_kind(token) == Some(true))
        && let Err(error) = send_stop(dir, control, true, authority).await
    {
        tracing::warn!(channel = key.destination.get(), %error, "agy recorded force stop held");
    }
    result
}

pub(crate) async fn recover_prompt(
    relay: Source<'_>,
    prompt: &output::RecordedPrompt,
    cancel: Option<&Arc<CancelToken>>,
    authority: Authority<'_>,
) -> Result<Option<output::RecordedPrompt>, String> {
    let mut update = authority.0.subscribe();
    if update.borrow().epoch() != Some(authority.1) || prompt.terminal.is_some() {
        return Ok(None);
    }
    tokio::select! {
        biased;
        _ = update.changed() => Err("agy recovery controller authority changed".into()),
        result = tokio::time::timeout(Duration::from_secs(10), reattach_prompt(relay, prompt, cancel, authority)) => {
            result.unwrap_or(Ok(None))
        }
    }
}

type PermissionFrames = BTreeMap<u64, (Value, String, Value)>;

async fn reattach_prompt(
    relay: Source<'_>,
    prompt: &output::RecordedPrompt,
    cancel: Option<&Arc<CancelToken>>,
    authority: Authority<'_>,
) -> Result<Option<output::RecordedPrompt>, String> {
    let (dir, header, key) = relay;
    if prompt.ownership() != (key, header.execution_nonce)
        || header.destination != key.destination.get()
    {
        return Err("agy recovery prompt differs from the relay".into());
    }
    let Some(controller) = Controller::attach_for_recovery(dir, header)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let end = controller.barrier().end;
    let (dir, header, start, id, session) = (
        dir.to_owned(),
        header.clone(),
        prompt.start,
        prompt.rpc_id,
        prompt.session.clone(),
    );
    let (prefix, pending, cancelling, ended) = tokio::task::spawn_blocking(move || {
        let mut prefix = Prefix::open(&dir, &header)?;
        let (pending, cancelling, ended) =
            pending_replies(&mut prefix, end, start, id, &session, key)?;
        Ok::<_, std::io::Error>((prefix, pending, cancelling, ended))
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    if ended {
        return read_prompt(relay).await;
    }
    let control = controller.prompt_control(relay.1, prompt.rpc_id, output::prompt_action(key));
    let mut driver = Driver {
        controller,
        prefix,
        next_id: prompt.rpc_id,
        session: Some(prompt.session.clone()),
        cancelling,
        cancel: cancel.map(Arc::as_ref),
        authority,
    };
    let forward = async {
        for (cause, (id, method, params)) in pending {
            driver.reply(cause, &id, &method, &params).await?;
        }
        let seat = driver.controller.steering_epoch().map(|epoch| {
            SteeringSeat::register(
                relay.0,
                relay.1,
                relay.2,
                epoch,
                authority.1,
                cancel.cloned(),
            )
        });
        loop {
            if let Some(mut output) = driver.next_prompt(relay).await?
                && output.terminal.is_some()
            {
                if let Some(seat) = &seat {
                    let mut open = seat.closing().await;
                    output = read_prompt(relay)
                        .await?
                        .ok_or("agy recovered foreground receipt changed")?;
                    if output.terminal.is_none() {
                        continue;
                    }
                    *open = false;
                }
                return Ok(Some(output));
            }
        }
    };
    drive_with_cancel(relay, &control, cancel.map(Arc::as_ref), authority, forward).await
}

fn pending_replies(
    prefix: &mut Prefix,
    end: u64,
    start: u64,
    prompt: u64,
    session: &str,
    key: TurnKey,
) -> std::io::Result<(PermissionFrames, bool, bool)> {
    let mut pending = BTreeMap::new();
    let mut cancelling = false;
    let mut ended = false;
    let mut open = BTreeSet::from([prompt]);
    let steering = format!("steering-prompt:{}:", key.nonce);
    while let Some(entry) = prefix.next_until(end)? {
        if entry.span.start <= start || ended {
            continue;
        }
        match &entry.record {
            Record::Inbound { raw } => match rpc::parse(raw) {
                Some(Inbound::Request { id, method, params }) => {
                    pending.insert(entry.span.start, (id, method, params));
                }
                Some(Inbound::Response { id, .. }) => {
                    open.remove(&id);
                    ended = open.is_empty();
                }
                _ => {}
            },
            Record::Accepted { action, .. } if action.key.starts_with(&steering) => {
                if let Some(id) = action.rpc_id.as_ref().and_then(Value::as_u64) {
                    open.insert(id);
                }
            }
            Record::Accepted { action, .. } if action.direction == Direction::Response => {
                if let Some((id, _, _)) = pending.remove(&action.cause)
                    && (action.key != format!("reply:{}", action.cause)
                        || action.rpc_id.as_ref() != Some(&id))
                {
                    return Err(super::super::invalid(
                        "agy recovered reply changed its cause",
                    ));
                }
            }
            Record::Accepted { action, .. } if action.direction == Direction::Notification => {
                if let Some(Inbound::Notification { method, params }) = rpc::parse(&action.raw)
                    && method == "session/cancel"
                    && params["sessionId"] == session
                {
                    cancelling = true;
                }
            }
            Record::Exit { .. } | Record::Seal => ended = true,
            _ => {}
        }
    }
    Ok((pending, cancelling, ended))
}

#[derive(Default)]
struct ResidentSetup {
    last_id: u64,
    initialized: Option<Value>,
    session: Option<String>,
    models: ModelOptions,
    context_lost: bool,
    rejected: BTreeSet<String>,
}

fn recorded_setup(
    prefix: &mut Prefix,
    end: u64,
    expected: Option<&str>,
) -> Result<ResidentSetup, String> {
    use super::super::idle::Activity;
    let now = std::time::Instant::now();
    let mut activity = Activity::new(now);
    let mut pending = BTreeMap::new();
    let mut setup = ResidentSetup::default();
    let mut fresh = false;
    while let Some(entry) = prefix.next_until(end).map_err(|error| error.to_string())? {
        activity.record(&entry.record, entry.span.start, now);
        match entry.record {
            Record::Accepted { action, .. } if action.direction == Direction::Request => {
                let Some(Inbound::Request { id, method, params }) = rpc::parse(&action.raw) else {
                    return Err("agy resident request is unreadable".into());
                };
                let id = id
                    .as_u64()
                    .filter(|id| *id > setup.last_id && *id < (1_u64 << 53) - 32)
                    .ok_or("agy resident request ids changed")?;
                if expected.is_none() && method == "session/prompt" {
                    return Err("agy setup recovery found an admitted prompt".into());
                }
                if method == "session/prompt" {
                    setup.context_lost = false;
                }
                pending.insert(id, (method, params));
                setup.last_id = id;
            }
            Record::Inbound { raw } => match rpc::parse(&raw) {
                Some(Inbound::Response { id, outcome }) => {
                    let Some((method, params)) = pending.remove(&id) else {
                        continue;
                    };
                    let reply = match outcome {
                        Ok(reply) => reply,
                        Err(error) => {
                            if matches!(method.as_str(), "session/load" | "session/resume")
                                && let Some(id) = params["sessionId"].as_str()
                                && restore::rejected(
                                    &method,
                                    &error,
                                    id,
                                    setup
                                        .initialized
                                        .as_ref()
                                        .and_then(|init| init.pointer("/agentInfo/version"))
                                        .and_then(Value::as_str),
                                )
                            {
                                setup.rejected.insert(id.to_owned());
                                setup.context_lost = true;
                            }
                            continue;
                        }
                    };
                    match method.as_str() {
                        "initialize" => {
                            wire::parse_initialize(&reply)?;
                            setup.initialized = Some(reply);
                        }
                        "session/new" | "session/load" | "session/resume" => {
                            fresh = method == "session/new";
                            let session = if fresh {
                                wire::parse_session_id(&reply)?
                            } else {
                                let selected = wire::parse_session_id(&params)?;
                                restore::confirm(&reply, &selected)?;
                                selected
                            };
                            if !session_files::is_native_session_id(&session) {
                                return Err("agy resident selector is invalid".into());
                            }
                            if setup.rejected.contains(&session) {
                                return Err(
                                    "agy resident setup returned a rejected selector".into()
                                );
                            }
                            if setup.session.as_ref() != Some(&session) {
                                setup.models = ModelOptions::default();
                            }
                            setup.session = Some(session);
                            setup.models.update(&reply);
                        }
                        "session/set_config_option"
                            if setup
                                .session
                                .as_deref()
                                .is_some_and(|session| params["sessionId"] == session) =>
                        {
                            setup.models.update(&reply);
                        }
                        _ => {}
                    }
                }
                Some(Inbound::Notification { method, params }) if method == "session/update" => {
                    if let Some(session) = setup.session.as_deref()
                        && let Some(wire::SessionUpdate::Config(data)) =
                            wire::session_update(&params, session)
                    {
                        setup.models.update(data);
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
    let selected = setup.session.as_deref().is_none_or(|session| {
        setup.initialized.is_some() && expected.map_or(fresh, |id| session == id)
    });
    if selected && pending.is_empty() && activity.quiet() {
        Ok(setup)
    } else {
        Err("agy resident relay has no settled matching setup".into())
    }
}

struct Driver<'a> {
    controller: Controller,
    prefix: Prefix,
    next_id: u64,
    session: Option<String>,
    cancelling: bool,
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
        mut handoff: Option<&mut bool>,
    ) -> Result<(), String> {
        let mut raw = serde_json::to_vec(&message).map_err(|error| error.to_string())?;
        raw.push(b'\n');
        let (gate, epoch) = self.authority;
        let cancel = self.cancel;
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
                    let mut send = || {
                        accept
                            .as_mut()
                            .poll(cx)
                            .map(|result| result.map(|_| ()).map_err(|error| error.to_string()))
                    };
                    if let Some(handoff) = handoff.take() {
                        let mut admit = || {
                            *handoff = true;
                            send()
                        };
                        if let Some(cancel) = cancel {
                            return cancel.with_live_admission(admit).unwrap_or_else(|| {
                                Poll::Ready(Err("agy prompt was cancelled before admission".into()))
                            });
                        }
                        return admit();
                    }
                    send()
                } else {
                    Poll::Ready(Err("agy recorded action is fenced".into()))
                }
            })
            .unwrap_or_else(|| Poll::Ready(Err("agy recorded action has no authority".into())))
        })
        .await
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call_reply(method, params)
            .await?
            .map_err(|error| rpc::rpc_message(&error, method))
    }

    async fn call_reply(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Result<Value, rpc::RpcError>, String> {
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
            None,
        )
        .await?;
        loop {
            if let Some(Inbound::Response {
                id: response,
                outcome,
            }) = self.next().await?
                && response == id
            {
                return Ok(outcome);
            }
        }
    }

    async fn next_prompt(
        &mut self,
        relay: Source<'_>,
    ) -> Result<Option<output::RecordedPrompt>, String> {
        let progress = self.next().await;
        let snapshot = read_prompt(relay).await?;
        if !snapshot
            .as_ref()
            .is_some_and(|prompt| prompt.terminal.is_some())
        {
            progress.map(drop)?;
        }
        Ok(snapshot)
    }

    async fn reply(
        &mut self,
        cause: u64,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> Result<(), String> {
        let permission = method == "session/request_permission";
        let authorised = permission
            && self
                .session
                .as_deref()
                .is_some_and(|session| params["sessionId"] == session)
            && !self.cancelling
            && !cancel_requested(self.cancel);
        let reply = if permission {
            rpc::response(id, wire::permission_outcome(params, !authorised))
        } else {
            rpc::error_response(id, rpc::METHOD_NOT_FOUND, "not supported by AgentDesk")
        };
        let key = format!("reply:{cause}");
        let mut started = false;
        let result = self
            .send(
                key.clone(),
                cause,
                Direction::Response,
                reply,
                authorised.then_some(&mut started),
            )
            .await;
        if authorised && !started && cancel_requested(self.cancel) {
            return self
                .send(
                    key,
                    cause,
                    Direction::Response,
                    rpc::response(id, wire::permission_outcome(params, true)),
                    None,
                )
                .await;
        }
        result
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
                    self.reply(span.start, id, method, params).await?;
                    return Ok(None);
                }
                Ok(inbound)
            }
            Some(Entry {
                record: Record::Accepted { action, .. },
                ..
            }) if action.direction == Direction::Notification => {
                if let Some(Inbound::Notification { method, params }) = rpc::parse(&action.raw)
                    && method == "session/cancel"
                    && params["sessionId"].as_str() == self.session.as_deref()
                    && self.session.is_some()
                {
                    self.cancelling = true;
                }
                Ok(None)
            }
            Some(Entry {
                record: Record::Seal,
                ..
            }) => Err("recorded ACP sealed its committed output".into()),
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
        refuse_bind: bool,
        bound: Option<String>,
        selector: Option<String>,
        rejected: Option<String>,
        terminal: Option<String>,
        written: Option<std::sync::Arc<tokio::sync::Notify>>,
    }

    impl RecordedObserver for Observation {
        async fn reject_selector(&mut self, rejected: &str) -> Result<(), String> {
            if self
                .selector
                .as_deref()
                .is_some_and(|current| current != rejected)
            {
                return Err("fixture selector changed".into());
            }
            self.selector = None;
            self.rejected = Some(rejected.to_owned());
            Ok(())
        }

        async fn bind(&mut self, session: &str) -> Result<(), String> {
            if self.refuse_bind {
                return Err("fixture bind refused".into());
            }
            self.bound = Some(session.into());
            self.selector = Some(session.into());
            Ok(())
        }

        async fn observed(&mut self, prompt: &output::RecordedPrompt) -> Result<(), String> {
            if let Some(written) = self.written.take() {
                written.notify_one();
            }
            if prompt.terminal.is_some() {
                self.terminal = Some(prompt.output.body.clone());
            }
            Ok(())
        }
    }

    struct TestRelay {
        launch: RelayLaunch,
        running: tokio::task::JoinHandle<std::io::Result<()>>,
        key: TurnKey,
    }

    impl TestRelay {
        fn plan() -> RecordedStdio {
            RecordedStdio {
                logical_channel: 41,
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
            }
        }

        fn scripted(root: &Path, script: &str, args: impl IntoIterator<Item = String>) -> Self {
            Self::start(
                root,
                &crate::services::agy_acp::Launch {
                    program: "/bin/sh".into(),
                    resolution: None,
                    args: ["-c".into(), script.into(), "fixture".into()]
                        .into_iter()
                        .chain(args)
                        .collect(),
                    cwd: root.to_owned(),
                    env: Vec::new(),
                    unset_env: Vec::new(),
                },
            )
        }

        fn start(root: &Path, provider: &crate::services::agy_acp::Launch) -> Self {
            Self::start_approved(root, provider, Self::plan())
        }

        fn start_approved(
            root: &Path,
            provider: &crate::services::agy_acp::Launch,
            plan: RecordedStdio,
        ) -> Self {
            let mut header = Header::new(41, plan.execution_nonce, "fixture".into());
            header.owner_node = Some(plan.owner.owner_node.clone());
            let dir = root.join("relay");
            let relay = Relay::create(&dir, header.clone()).unwrap();
            let child = tokio::process::Command::new(&provider.program)
                .args(&provider.args)
                .current_dir(root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            Self {
                launch: RelayLaunch {
                    plan,
                    header,
                    dir,
                    cwd: root.to_owned(),
                    command: "fixture".into(),
                },
                running: tokio::spawn(relay.run(child)),
                key: TurnKey {
                    destination: NonZeroU64::new(41).unwrap(),
                    id: NonZeroU64::new(19).unwrap(),
                    nonce: Uuid::new_v4(),
                },
            }
        }

        fn request<'a>(&self, cancel: Option<&'a CancelToken>) -> RecordedRequest<'a> {
            RecordedRequest {
                key: self.key,
                prompt: "original",
                system: None,
                model: None,
                resume: None,
                cancel,
                budget: WAIT_CAP,
            }
        }

        fn accepted(&self, method: &str) -> usize {
            let mut prefix = Prefix::open(self.launch.dir(), self.launch.header()).unwrap();
            let end = prefix.durable_end().unwrap();
            let mut count = 0;
            while let Some(entry) = prefix.next_until(end).unwrap() {
                if let Record::Accepted { action, .. } = entry.record {
                    let frame: Value = serde_json::from_slice(&action.raw).unwrap();
                    count += usize::from(frame["method"] == method);
                }
            }
            count
        }
    }

    impl Drop for TestRelay {
        fn drop(&mut self) {
            self.running.abort();
        }
    }

    #[tokio::test]
    async fn confirmed_spawn_failure_releases_only_the_exact_unstarted_relay() {
        let _runtime = crate::config::TestRuntimeRootGuard::new();
        let root = tempfile::tempdir_in("/tmp").unwrap();
        for failed in [false, true] {
            let plan = TestRelay::plan();
            let path = root.path().join("no-provider");
            let provider = crate::services::agy_acp::Launch {
                program: path.clone(),
                resolution: None,
                args: Vec::new(),
                cwd: root.path().to_owned(),
                env: Vec::new(),
                unset_env: Vec::new(),
            };
            let launch = RelayLaunch::prepare(
                &root.path().join("ar"),
                plan,
                &provider,
                "fixture".into(),
                &path,
            )
            .unwrap();
            if failed {
                let spec = launch.dir().parent().unwrap().join("spec.json");
                let failure = await_within(super::super::serve(&spec), WAIT_CAP)
                    .await
                    .unwrap_err();
                assert_eq!(failure.kind(), std::io::ErrorKind::NotFound);
            } else {
                drop(Relay::create(launch.dir(), launch.header().clone()).unwrap());
            }
            let owner = &launch.plan().owner;
            let source = launch.cancel_source().unwrap();
            let inactive = |node: &str| {
                RelayLaunch::inactive(
                    root.path().to_str().unwrap(),
                    &launch.plan().nonce(),
                    &owner.channel_id,
                    node,
                    Some(&source),
                )
                .unwrap()
            };
            assert_eq!(inactive(&owner.owner_node), failed);
            assert!(!inactive("different-owner"));
            if failed {
                let mut prefix = Prefix::open(launch.dir(), launch.header()).unwrap();
                let end = prefix.durable_end().unwrap();
                while let Some(entry) = prefix.next_until(end).unwrap() {
                    assert!(!matches!(
                        entry.record,
                        Record::Exit { .. } | Record::Accepted { .. }
                    ));
                }
            }
        }
    }

    #[tokio::test]
    async fn failed_recorded_startup_retires_before_any_prompt() {
        for mode in ["initialize", "session/new", "config", "refuse", "invalid"] {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let mut relay = TestRelay::scripted(
                root.path(),
                r#"
                while IFS= read -r frame; do
                  case "$frame" in
                    *'"method":"initialize"'*)
                      case "$1" in
                        initialize) : > setup-received ;;
                        refuse) printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"fixture refused"}}' ;;
                        *) printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}' ;;
                      esac ;;
                    *'"method":"session/new"'*)
                      if [ "$1" = invalid ]; then
                        printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{}}'
                      elif [ "$1" = config ]; then
                        printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","configOptions":[{"id":"model","type":"select","options":[{"value":"fixture"}]}]}}'
                      else
                        : > setup-received
                      fi ;;
                    *'"method":"session/set_config_option"'*) : > setup-received ;;
                  esac
                done
            "#,
                [mode.to_owned()],
            );
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            let mut observation = Observation::default();
            let mut started = Box::pin(prompt_recorded(
                &relay.launch,
                RecordedRequest {
                    model: (mode == "config").then_some("fixture"),
                    budget: Duration::from_secs(300),
                    ..relay.request(None)
                },
                (&gate, epoch),
                &mut observation,
            ));
            if matches!(mode, "initialize" | "session/new" | "config") {
                let accepted = async {
                    while !root.path().join("setup-received").exists() {
                        tokio::task::yield_now().await;
                    }
                };
                tokio::select! {
                    biased;
                    early = &mut started => panic!("setup returned before the deadline: {early:?}"),
                    _ = await_within(accepted, WAIT_CAP) => {}
                }
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(89)).await;
                tokio::select! {
                    biased;
                    early = &mut started => panic!("setup returned before 90 seconds: {early:?}"),
                    _ = tokio::task::yield_now() => {}
                }
                tokio::time::advance(Duration::from_secs(1)).await;
                tokio::time::resume();
            }
            let result = await_within(started, WAIT_CAP).await;
            assert!(
                matches!(result, Err(PromptFailure::Unsent(_))),
                "{result:?}"
            );
            assert_eq!(relay.accepted("session/prompt"), 0);
            assert!(observation.bound.is_none());
            await_within(&mut relay.running, WAIT_CAP)
                .await
                .unwrap()
                .unwrap();
            let mut prefix = Prefix::open(relay.launch.dir(), relay.launch.header()).unwrap();
            let end = prefix.durable_end().unwrap();
            assert!(crate::services::agy_acp::relay::sealed_quiet(prefix, end).unwrap());
            assert!(
                Controller::attach(relay.launch.dir(), relay.launch.header())
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn exact_resume_refusal_starts_one_new_session_before_prompt_admission() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        for (code, version, fresh) in [
            ("-32002", "2.0", true),
            ("-32000", "2.0", false),
            ("-32002", "1.0", false),
        ] {
            let directory = tempfile::tempdir_in(root.path()).unwrap();
            let relay = TestRelay::scripted(
                directory.path(),
                r#"
                while IFS= read -r frame; do
                  case "$frame" in
                    *'"method":"initialize"'*)
                      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"resume":{}}}}}' ;;
                    *'"method":"session/resume"'*)
                      printf '{"jsonrpc":"%s","id":2,"error":{"code":%s,"message":"fixture rejected"}}\n' "$2" "$1" ;;
                    *'"method":"session/new"'*)
                      printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7"}}' ;;
                    *'"method":"session/prompt"'*)
                      printf '%s\n' '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}' ;;
                  esac
                done
            "#,
                [code.to_owned(), version.to_owned()],
            );
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            let mut observation = Observation::default();
            let result = await_within(
                prompt_recorded(
                    &relay.launch,
                    RecordedRequest {
                        resume: Some("01234567-1234-4123-8123-0123456789ab"),
                        ..relay.request(None)
                    },
                    (&gate, epoch),
                    &mut observation,
                ),
                WAIT_CAP,
            )
            .await;
            assert_eq!(relay.accepted("session/resume"), 1);
            assert_eq!(relay.accepted("session/new"), usize::from(fresh));
            assert_eq!(relay.accepted("session/prompt"), usize::from(fresh));
            let recovered =
                output::recorded_prompt(relay.launch.dir(), relay.launch.header(), relay.key)
                    .unwrap();
            if fresh {
                result.unwrap();
                assert_eq!(
                    observation.bound.as_deref(),
                    Some("7c9e6679-7425-40de-944b-e07fc1f90ae7")
                );
                assert!(recovered.unwrap().context_lost);
            } else {
                assert!(
                    matches!(result, Err(PromptFailure::Unsent(_))),
                    "{result:?}"
                );
                assert!(observation.bound.is_none());
                assert!(recovered.is_none());
            }
        }
    }

    const OLD_SELECTOR: &str = "01234567-1234-4123-8123-0123456789ab";
    const NEW_SELECTOR: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
    const APPEND: &str = "restart regression system instruction";

    fn restart_provider(root: &Path, mode: &str, fresh: &str) -> TestRelay {
        TestRelay::scripted(
            root,
            r#"while IFS= read -r frame; do
  printf '%s\n' "$frame" >> wire.jsonl
  id=${frame#*'"id":'}
  id=${id%%,*}
  case "$frame" in
    *'"method":"initialize"'*)
      case "$1" in load|load_missing|unsupported|wrong) load=true ;; *) load=false ;; esac
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":%s,"sessionCapabilities":{"resume":{}},"_meta":{"antigravity":{"systemPrompt":{"append":true}}}}}}\n' "$id" "$load" ;;
    *'"method":"session/load"'*)
      case "$1" in
        load_missing) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"Failed to read session %s; retry, or load it with session/load"}}\n' "$id" "$3" ;;
        unsupported) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unsupported"}}\n' "$id" ;;
        wrong) printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"%s"}}\n' "$id" "$2" ;;
        *)
          printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"historical text"}}}}\n' "$3"
          printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"tool_call","toolCallId":"historical-tool","title":"historical tool","status":"pending"}}}\n' "$3"
          printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
      esac ;;
    *'"method":"session/resume"'*)
      case "$1" in
        missing) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"Failed to read session %s; retry, or load it with session/load"}}\n' "$id" "$3" ;;
        recovers)
          if [ -f one-transient ]; then printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
          else : > one-transient; printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"still busy"}}\n' "$id"; fi ;;
        transient) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"still busy"}}\n' "$id" ;;
        auth) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"authentication required"}}\n' "$id" ;;
        malformed) printf '{"jsonrpc":"1.0","id":%s,"error":{"code":-32603,"message":"Failed to read session %s; retry, or load it with session/load"}}\n' "$id" "$3" ;;
        *) printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
      esac ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"%s"}}\n' "$id" "$2" ;;
    *'"method":"session/prompt"'*)
      case "$frame" in *'"sessionId":"'"$2"'"'*) selected=$2 ;; *) selected=$3 ;; esac
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"only new answer"}}}}\n' "$selected"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id" ;;
  esac
done"#,
            [mode.to_owned(), fresh.to_owned(), OLD_SELECTOR.to_owned()],
        )
    }

    fn wire_frames(root: &Path) -> Vec<Value> {
        std::fs::read_to_string(root.join("wire.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    async fn run_restart_fixture(
        relay: &TestRelay,
        selector: Option<&str>,
        text: &str,
        observer: &mut Observation,
    ) -> Result<(), PromptFailure> {
        let gate = OwnershipGate::default();
        await_within(
            prompt_recorded(
                &relay.launch,
                RecordedRequest {
                    prompt: text,
                    system: Some(APPEND),
                    resume: selector,
                    ..relay.request(None)
                },
                (&gate, gate.acquired()),
                observer,
            ),
            WAIT_CAP,
        )
        .await
    }

    fn assert_only_delivered(root: &Path, conversation: &str, text: &str) {
        let observed: Vec<_> = wire_frames(root)
            .into_iter()
            .filter(|frame| frame["method"] == "session/prompt")
            .map(|frame| frame["params"].clone())
            .collect();
        assert_eq!(observed, [wire::prompt_params(conversation, text)]);
    }

    #[tokio::test]
    async fn recorded_cold_load_keeps_cwd_and_system_append_without_rendering_history() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        for (scenario, initial, selected, method) in [
            ("new", None, NEW_SELECTOR, "session/new"),
            ("load", Some(OLD_SELECTOR), OLD_SELECTOR, "session/load"),
            (
                "unsupported",
                Some(OLD_SELECTOR),
                OLD_SELECTOR,
                "session/resume",
            ),
            ("resume", Some(OLD_SELECTOR), OLD_SELECTOR, "session/resume"),
        ] {
            let directory = tempfile::tempdir_in(root.path()).unwrap();
            let mut relay = restart_provider(directory.path(), scenario, NEW_SELECTOR);
            let mut seen = Observation::default();
            run_restart_fixture(&relay, initial, "deliver after boot", &mut seen)
                .await
                .unwrap();
            assert_only_delivered(directory.path(), selected, "deliver after boot");
            let frames = wire_frames(directory.path());
            assert!(frames.iter().any(|frame| frame["method"] == method));
            if scenario == "load" {
                assert!(
                    !frames
                        .iter()
                        .any(|frame| frame["method"] == "session/resume")
                );
            }
            for frame in frames.iter().filter(|frame| {
                ["session/load", "session/resume", "session/new"]
                    .iter()
                    .any(|method| frame["method"] == *method)
            }) {
                let expected =
                    wire::new_session_params(directory.path().to_str().unwrap(), Some(APPEND));
                for field in ["cwd", "mcpServers", "_meta"] {
                    assert_eq!(
                        frame["params"][field], expected[field],
                        "{scenario}: {field}"
                    );
                }
            }
            let delivered =
                output::recorded_prompt(relay.launch.dir(), relay.launch.header(), relay.key)
                    .unwrap()
                    .unwrap();
            assert_eq!(seen.bound.as_deref(), Some(selected));
            assert_eq!(delivered.output.body, "only new answer");
            assert!(delivered.output.tools.is_empty());
            assert!(!delivered.context_lost);
            if scenario == "load" {
                relay.launch.command.clear();
                let key = TurnKey {
                    id: NonZeroU64::new(20).unwrap(),
                    nonce: Uuid::new_v4(),
                    ..relay.key
                };
                let gate = OwnershipGate::default();
                await_within(
                    prompt_recorded(
                        &relay.launch,
                        RecordedRequest {
                            key,
                            prompt: "keep going",
                            resume: initial,
                            ..relay.request(None)
                        },
                        (&gate, gate.acquired()),
                        &mut seen,
                    ),
                    WAIT_CAP,
                )
                .await
                .unwrap();
                let followup =
                    output::recorded_prompt(relay.launch.dir(), relay.launch.header(), key)
                        .unwrap()
                        .unwrap();
                assert_eq!(followup.conversation, delivered.conversation);
                assert_eq!(followup.output.body, "only new answer");
                assert!(followup.output.tools.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn exact_failed_to_read_selector_is_replaced_and_both_inputs_are_delivered() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        for mode in ["missing", "load_missing"] {
            let first = tempfile::tempdir_in(root.path()).unwrap();
            let second = tempfile::tempdir_in(root.path()).unwrap();
            let original = restart_provider(first.path(), mode, NEW_SELECTOR);
            let mut seen = Observation {
                selector: Some(OLD_SELECTOR.into()),
                ..Observation::default()
            };
            run_restart_fixture(
                &original,
                Some(OLD_SELECTOR),
                "keep this original",
                &mut seen,
            )
            .await
            .unwrap();
            assert_eq!(seen.rejected.as_deref(), Some(OLD_SELECTOR));
            assert_eq!(seen.selector.as_deref(), Some(NEW_SELECTOR));
            assert_only_delivered(first.path(), NEW_SELECTOR, "keep this original");
            let delivered = output::recorded_prompt(
                original.launch.dir(),
                original.launch.header(),
                original.key,
            )
            .unwrap()
            .unwrap();
            assert!(delivered.context_lost);
            assert_eq!(delivered.output.body, "only new answer");

            let selector = seen.selector.clone().unwrap();
            let after_restart = restart_provider(second.path(), "resume", NEW_SELECTOR);
            run_restart_fixture(
                &after_restart,
                Some(&selector),
                "next after restart",
                &mut seen,
            )
            .await
            .unwrap();
            assert_only_delivered(second.path(), NEW_SELECTOR, "next after restart");
            let frames = wire_frames(second.path());
            assert!(
                frames
                    .iter()
                    .any(|frame| frame["method"] == "session/resume"
                        && frame["params"]["sessionId"] == NEW_SELECTOR)
            );
            assert!(
                !frames
                    .iter()
                    .any(|frame| frame["params"]["sessionId"] == OLD_SELECTOR)
            );
        }
    }

    #[tokio::test]
    async fn transient_recorded_resume_retries_then_delivers_without_invalidating_the_selector() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        for (mode, delivered) in [("recovers", OLD_SELECTOR), ("transient", NEW_SELECTOR)] {
            let directory = tempfile::tempdir_in(root.path()).unwrap();
            let relay = restart_provider(directory.path(), mode, NEW_SELECTOR);
            let mut seen = Observation {
                selector: Some(OLD_SELECTOR.into()),
                ..Observation::default()
            };
            run_restart_fixture(&relay, Some(OLD_SELECTOR), "surviving input", &mut seen)
                .await
                .unwrap();
            assert!(seen.rejected.is_none());
            assert_eq!(seen.selector.as_deref(), Some(delivered));
            assert_only_delivered(directory.path(), delivered, "surviving input");
        }
    }

    #[tokio::test]
    async fn recorded_unproven_resume_never_dispatches_input_or_clears_current_selector() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        for (mode, selector) in [
            ("missing", NEW_SELECTOR),
            ("auth", OLD_SELECTOR),
            ("malformed", OLD_SELECTOR),
            ("wrong", OLD_SELECTOR),
        ] {
            let directory = tempfile::tempdir_in(root.path()).unwrap();
            let relay = restart_provider(directory.path(), mode, NEW_SELECTOR);
            let mut seen = Observation {
                selector: Some(selector.into()),
                ..Observation::default()
            };
            let result =
                run_restart_fixture(&relay, Some(OLD_SELECTOR), "original", &mut seen).await;
            assert!(
                matches!(result, Err(PromptFailure::Unsent(_))),
                "{mode}: {result:?}"
            );
            assert_eq!(seen.selector.as_deref(), Some(selector), "{mode}");
            assert!(seen.rejected.is_none(), "{mode}");
            assert!(seen.bound.is_none(), "{mode}");
            assert!(
                wire_frames(directory.path())
                    .iter()
                    .all(|frame| frame["method"] != "session/prompt"
                        && frame["method"] != "session/new"),
                "{mode}"
            );
            assert!(
                output::recorded_prompt(relay.launch.dir(), relay.launch.header(), relay.key)
                    .unwrap()
                    .is_none(),
                "{mode}"
            );
        }
    }

    #[tokio::test]
    async fn setup_refusal_or_pre_cancel_never_hands_off_a_recorded_prompt() {
        await_within(
            async {
                for cancelled in [false, true] {
                    let root = tempfile::tempdir_in("/tmp").unwrap();
                    let provider =
                        crate::services::agy_acp::fake_agent::fake_launch(root.path(), "auth");
                    let relay = TestRelay::start(root.path(), &provider);
                    let gate = OwnershipGate::default();
                    let cancel = CancelToken::new();
                    if cancelled {
                        cancel.publish_cancel("explicit_stop");
                    }
                    let mut seen = Observation::default();
                    let result = prompt_recorded(
                        &relay.launch,
                        relay.request(Some(&cancel)),
                        (&gate, gate.acquired()),
                        &mut seen,
                    )
                    .await;
                    assert!(
                        matches!(&result, Err(PromptFailure::Unsent(_))),
                        "{result:?}"
                    );
                    assert!(seen.bound.is_none());
                    assert_eq!(relay.accepted("session/prompt"), 0);
                    assert_eq!(relay.accepted("initialize"), usize::from(!cancelled));
                }
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test]
    async fn failed_fresh_setup_fences_the_rejected_selector_on_reattach() {
        let old = "01234567-1234-4123-8123-0123456789ab";
        let new = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
        for (selector, failure) in [
            (old, "rejected selector"),
            (new, "bind refused"),
            (new, "config refused"),
        ] {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let mut relay = TestRelay::scripted(
                root.path(),
                r#"
while IFS= read -r frame; do
  case "$frame" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"resume":{}}}}}' ;;
    *'"method":"session/resume"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32002,"message":"fixture rejected"}}' ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":3,"result":{"sessionId":"%s","configOptions":[{"id":"model","type":"select","options":[{"value":"fixture"}]}]}}\n' "$1" ;;
    *'"method":"session/set_config_option"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":4,"error":{"code":-32602,"message":"config refused"}}' ;;
  esac
done"#,
                [selector.to_owned()],
            );
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            let mut seen = Observation {
                refuse_bind: failure == "bind refused",
                ..Observation::default()
            };
            let first = RecordedRequest {
                resume: Some(old),
                model: (failure == "config refused").then_some("fixture"),
                ..relay.request(None)
            };
            let result = await_within(
                prompt_recorded(&relay.launch, first, (&gate, epoch), &mut seen),
                WAIT_CAP,
            )
            .await;
            assert!(
                matches!(&result, Err(PromptFailure::Unsent(why)) if why.contains(failure)),
                "{result:?}"
            );
            relay.launch.command.clear();
            let next = RecordedRequest {
                key: TurnKey {
                    id: NonZeroU64::new(20).unwrap(),
                    nonce: Uuid::new_v4(),
                    ..relay.key
                },
                resume: Some(old),
                ..relay.request(None)
            };
            let retry = await_within(
                prompt_recorded(
                    &relay.launch,
                    next,
                    (&gate, epoch),
                    &mut Observation::default(),
                ),
                WAIT_CAP,
            )
            .await;
            assert!(matches!(retry, Err(PromptFailure::Unsent(_))));
            await_within(&mut relay.running, WAIT_CAP)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(relay.accepted("session/new"), 1);
            assert_eq!(relay.accepted("session/prompt"), 0);
        }
    }

    #[tokio::test]
    async fn recorded_cancel_interrupts_a_parked_after_without_replaying_the_prompt() {
        await_within(async {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let trace = root.path().join("stdin.jsonl");
            let relay = TestRelay::scripted(root.path(),
                    r#"while IFS= read -r frame; do
  printf '%s\n' "$frame" >> "$1"
  case "$frame" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}' ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7"}}' ;;
    *'"method":"session/cancel"'*'"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":"permission","method":"session/request_permission","params":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","options":[{"kind":"allow_once","optionId":"once"}]}}' ;;
    *'"id":"permission"'*'"outcome":"cancelled"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"cancelled"}}' ;;
    *'"id":"permission"'*) exit 3 ;;
  esac
done"#,
                [trace.to_string_lossy().into_owned()],);
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            let written = std::sync::Arc::new(tokio::sync::Notify::new());
            let mut seen = Observation {
                written: Some(written.clone()),
                ..Observation::default()
            };
            let request_stop = async {
                written.notified().await;
                let header = relay.launch.header();
                assert!(crate::services::agy_acp::relay::cancel_execution(
                    relay.launch.dir(),
                    crate::services::agy_acp::relay::CancelExecution {
                        destination: header.destination,
                        execution_nonce: header.execution_nonce,
                        log_id: header.log_id,
                        owner_node: header.owner_node.clone().unwrap(),
                        turn_nonce: relay.key.nonce,
                    },
                ).await.unwrap());
            };
            let (outcome, ()) = tokio::join!(
                prompt_recorded(&relay.launch, relay.request(None), (&gate, epoch), &mut seen),
                request_stop,
            );
            outcome.unwrap();
            let prompt = output::recorded_prompt(relay.launch.dir(), relay.launch.header(), relay.key)
                .unwrap()
                .unwrap();
            assert!(matches!(prompt.terminal, Some((_, output::RecordedTerminal::Stop(wire::StopReason::Cancelled)))));
            assert_eq!(relay.accepted("session/prompt"), 1);
            assert_eq!(relay.accepted("session/cancel"), 1);
            assert_eq!(std::fs::read_to_string(trace).unwrap().lines().filter(|line| line.contains("session/cancel")).count(), 1);
        }, Duration::from_secs(5)).await;
    }

    #[tokio::test]
    async fn recovered_prompt_after_300s_timeout_forwards_mailbox_stop_and_denies_permission() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let cancel = Arc::new(CancelToken::new());
        let mut relay = TestRelay::scripted(
            root.path(),
            r#"while IFS= read -r frame; do
  case "$frame" in
    *'"method":"initialize"'*)
      printf '%s
' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}' ;;
    *'"method":"session/new"'*)
      printf '%s
' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7"}}' ;;
    *'"method":"session/cancel"'*)
      printf '%s
' '{"jsonrpc":"2.0","id":"permission","method":"session/request_permission","params":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","options":[{"kind":"allow_once","optionId":"once"}]}}' ;;
    *'"id":"permission"'*'"outcome":"cancelled"'*)
      printf '%s
' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"cancelled"}}' ;;
    *'"id":"permission"'*) exit 3 ;;
  esac
done"#,
            [],
        );
        relay.key.nonce = cancel.turn_nonce().unwrap().parse().unwrap();
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let written = std::sync::Arc::new(tokio::sync::Notify::new());
        let mut seen = Observation {
            written: Some(written.clone()),
            ..Observation::default()
        };
        let request = RecordedRequest {
            budget: Duration::from_secs(300),
            ..relay.request(Some(&cancel))
        };
        let drive = prompt_recorded(&relay.launch, request, (&gate, epoch), &mut seen);
        tokio::pin!(drive);
        tokio::select! {
            stopped = drive.as_mut() => panic!("original drive stopped early: {stopped:?}"),
            () = await_within(written.notified(), WAIT_CAP) => {}
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(300)).await;
        let timed_out = drive.await;
        tokio::time::resume();
        assert!(matches!(timed_out, Err(PromptFailure::Held(_))));
        assert_eq!(relay.accepted("session/prompt"), 1);
        assert_eq!(relay.accepted("session/cancel"), 0);

        cancel.publish_cancel("explicit_stop");
        let source = (relay.launch.dir(), relay.launch.header(), relay.key);
        let open = read_prompt(source).await.unwrap().unwrap();
        assert!(open.terminal.is_none());
        let done = await_within(
            async {
                loop {
                    if let Some(done) = recover_prompt(source, &open, Some(&cancel), (&gate, epoch))
                        .await
                        .unwrap()
                    {
                        break done;
                    }
                    tokio::task::yield_now().await;
                }
            },
            WAIT_CAP,
        )
        .await;
        assert!(matches!(
            done.terminal,
            Some((
                _,
                output::RecordedTerminal::Stop(wire::StopReason::Cancelled)
            ))
        ));
        assert_eq!(relay.accepted("session/prompt"), 1);
        assert_eq!(relay.accepted("session/cancel"), 1);
    }

    #[tokio::test]
    async fn force_stop_after_an_accepted_prompt_ends_the_child_and_keeps_failure_custody() {
        await_within(async {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let trace = root.path().join("stdin.jsonl");
            let mut relay = TestRelay::scripted(root.path(), r#"while IFS= read -r frame; do
  printf '%s\n' "$frame" >> "$1"
  case "$frame" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}' ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7"}}' ;;
  esac
done"#, [trace.to_string_lossy().into_owned()]);
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            let cancel = CancelToken::new();
            let written = std::sync::Arc::new(tokio::sync::Notify::new());
            let mut observed = Observation { written: Some(written.clone()), ..Observation::default() };
            let request = relay.request(Some(&cancel));
            let (result, ()) = tokio::join!(
                prompt_recorded(&relay.launch, request, (&gate, epoch), &mut observed),
                async {
                    written.notified().await;
                    cancel.publish_cancel("session_teardown");
                },
            );
            result.unwrap();
            (&mut relay.running).await.unwrap().unwrap();
            let prompt = output::recorded_prompt(relay.launch.dir(), relay.launch.header(), relay.key)
                .unwrap().unwrap();
            assert!(matches!(prompt.terminal, Some((_, output::RecordedTerminal::Exited))));
            assert_eq!(relay.accepted("session/prompt"), 1);
            assert_eq!(relay.accepted("session/cancel"), 1);
            assert_eq!(
                std::fs::read_to_string(trace).unwrap().lines()
                    .filter(|line| line.contains("session/cancel"))
                    .count(),
                1,
            );
        }, Duration::from_secs(9)).await;
    }

    #[tokio::test]
    async fn steering_accepted_before_a_reply_survives_the_next_controller_without_resend() {
        await_within(async {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let relay = TestRelay::scripted(root.path(), r#"
                IFS= read -r a || exit 1
                IFS= read -r b || exit 2
                printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}}'
                printf '%s\n' '{"jsonrpc":"2.0","id":"perm","method":"session/request_permission","params":{"sessionId":"11111111-1111-4111-8111-111111111111","options":[]}}'
                IFS= read -r answer || exit 3
                printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}}'
                IFS= read -r stop
            "#, []);
            let (dir, header, key) = (relay.launch.dir(), relay.launch.header(), relay.key);
            let mut controller = Controller::attach(dir, header).await.unwrap();
            let epoch = controller.steering_epoch().unwrap();
            let cause = controller.intent(output::prompt_intent(key)).await.unwrap();
            let mut raw = rpc::request(1, "session/prompt",
                wire::prompt_params("11111111-1111-4111-8111-111111111111", "A")).to_string().into_bytes();
            raw.push(b'\n');
            controller.accept(Action {
                key: output::prompt_action(key), cause: cause.start, members: vec![],
                direction: Direction::Request, rpc_id: Some(json!(1)), raw,
            }).await.unwrap();
            let steering = || crate::services::agy_acp::relay::SteerRequest {
                header: header.clone(), epoch, key, message: 20, original: "B".into(),
            };
            assert!(crate::services::agy_acp::relay::submit_steering(dir, steering(), &std::sync::atomic::AtomicBool::new(false)).await.unwrap());
            let fence = async |message| {
                let end = crate::services::agy_acp::relay::fence_steering(
                    dir, header.clone(), epoch, key, message,
                ).await.unwrap();
                crate::services::agy_acp::relay::observe_steering_at_barrier(
                    dir, header, key, message, epoch, end,
                ).await.unwrap()
            };
            assert!(fence(20).await);
            assert!(!fence(21).await);
            let delayed = crate::services::agy_acp::relay::SteerRequest {
                message: 21, ..steering()
            };
            assert!(!crate::services::agy_acp::relay::submit_steering(dir, delayed, &std::sync::atomic::AtomicBool::new(false)).await.unwrap());
            assert!(controller.frontier().await.is_ok());
            drop(controller);
            let gate = OwnershipGate::default();
            let gateway = gate.acquired();
            let prompt = loop {
                if let Some(prompt) = read_prompt((dir, header, key)).await.unwrap() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            };
            assert!(prompt.terminal.is_none());
            let finished = loop {
                if let Some(prompt) = recover_prompt((dir, header, key), &prompt, None, (&gate, gateway)).await.unwrap() {
                    break prompt;
                }
                tokio::task::yield_now().await;
            };
            assert!(finished.terminal.is_some());
            assert_eq!(finished.steered, BTreeSet::from([20]));
            assert_eq!(relay.accepted("session/prompt"), 2);
        }, WAIT_CAP).await;
    }

    #[tokio::test]
    async fn refused_b_does_not_replace_a_successful_terminal_or_become_successful_membership() {
        await_within(async {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let relay = TestRelay::scripted(root.path(), r#"
                IFS= read -r a || exit 1
                IFS= read -r b || exit 2
                printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32002,"message":"refused"}}'
                printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"11111111-1111-4111-8111-111111111111","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"A answer"}}}}'
                printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}}'
                IFS= read -r stop
            "#, []);
            let (dir, header, key) = (relay.launch.dir(), relay.launch.header(), relay.key);
            let mut controller = Controller::attach(dir, header).await.unwrap();
            let epoch = controller.steering_epoch().unwrap();
            let cause = controller.intent(output::prompt_intent(key)).await.unwrap();
            let mut raw = rpc::request(1, "session/prompt",
                wire::prompt_params("11111111-1111-4111-8111-111111111111", "A")).to_string().into_bytes();
            raw.push(b'\n');
            let accepted = controller.accept(Action {
                key: output::prompt_action(key), cause: cause.start, members: vec![],
                direction: Direction::Request, rpc_id: Some(json!(1)), raw,
            }).await.unwrap();
            let request = crate::services::agy_acp::relay::SteerRequest {
                header: header.clone(), epoch, key, message: 20, original: "B".into(),
            };
            assert!(crate::services::agy_acp::relay::submit_steering(dir, request, &std::sync::atomic::AtomicBool::new(false)).await.unwrap());
            let mut end = accepted.end;
            let finished = loop {
                if let Some(prompt) = read_prompt((dir, header, key)).await.unwrap()
                    && prompt.terminal.is_some()
                {
                    break prompt;
                }
                end = controller.after(end).await.unwrap();
            };
            assert_eq!(finished.output.body, "A answer");
            assert!(matches!(finished.terminal, Some((_, output::RecordedTerminal::Stop(wire::StopReason::EndTurn)))));
            assert!(finished.steered.is_empty());
            assert_eq!(relay.accepted("session/prompt"), 2);
        }, WAIT_CAP).await;
    }

    #[tokio::test]
    async fn approved_execution_uses_recorded_provider_pipes_and_seals_one_prompt() {
        await_within(
            async {
                let root = tempfile::tempdir_in("/tmp").unwrap();
                let launch = crate::services::agy_acp::fake_agent::fake_launch(root.path(), "uuid");
                let plan = TestRelay::plan();
                assert!(
                    ExecutionPlan::select(false, true, Some(plan.clone()))
                        .recorded
                        .is_none()
                );
                let approved = ExecutionPlan::select(true, true, Some(plan))
                    .recorded
                    .unwrap();
                let mut relay = TestRelay::start_approved(root.path(), &launch, approved);
                let key = relay.key;
                let approved = &mut relay.launch;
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
                prompt_recorded(approved, request(), (&gate, epoch), &mut observed)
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
                    prompt_recorded(approved, request(), (&gate, epoch), &mut observed)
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
                    approved,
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
                relay.running.abort();
                assert!((&mut relay.running).await.unwrap_err().is_cancelled());
            },
            WAIT_CAP,
        )
        .await;
    }
}
