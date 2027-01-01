use super::*;
use crate::services::agy_acp::dialect::Dialect;

pub(super) async fn bounded_setup<T>(
    deadline: Instant,
    setup: oneshot::Receiver<()>,
    forward: impl Future<Output = T>,
) -> Option<T> {
    tokio::pin!(forward);
    tokio::select! {
        biased;
        result = &mut forward => Some(result),
        Ok(()) = setup => Some(forward.await),
        _ = tokio::time::sleep_until(deadline) => None,
    }
}

const RECOVERY_LOST: &str = "agy recovery controller authority changed";

pub(super) fn recovery_watch(
    (gate, epoch): Authority<'_>,
) -> Result<watch::Receiver<GatewayObservation>, String> {
    let updates = gate.subscribe();
    if updates.borrow().epoch() != Some(epoch) {
        return Err(RECOVERY_LOST.into());
    }
    Ok(updates)
}

pub(super) fn recovery_cancel(cancel: Option<&Arc<CancelToken>>, key: TurnKey) -> Arc<CancelToken> {
    cancel.cloned().unwrap_or_else(|| {
        Arc::new(CancelToken::from_persisted_turn_nonce(Some(
            key.nonce.to_string(),
        )))
    })
}

pub(super) async fn while_owned<T>(
    mut updates: watch::Receiver<GatewayObservation>,
    run: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::select! {
        biased;
        _ = updates.changed() => Err(RECOVERY_LOST.into()),
        result = run => result,
    }
}

impl Driver<'_> {
    pub(super) async fn take_missing_session(
        &mut self,
        resident: &mut Option<String>,
    ) -> Result<Option<String>, String> {
        let Some(session) = resident.as_deref().filter(|_| self.dialect.streams()) else {
            return Ok(None);
        };
        let method = "session/set_config_option";
        let probe = || json!({"sessionId": session, "configId": "agentdesk-session-presence", "value": "check"});
        let target = || json!({"sessionId": session});
        let closed =
            |error: &rpc::RpcError| error.exact && error.code == -32603 && error.data.is_null();
        let mut reply = self.call_reply(method, probe()).await?;
        if reply.as_ref().is_err_and(closed)
            && self.call("session/status", target()).await?["status"] == "open"
        {
            reply = self.call_reply(method, probe()).await?;
            if reply.as_ref().is_err_and(closed) {
                self.call("session/close", target()).await?;
                reply = self.call_reply(method, probe()).await?;
            }
        }
        match reply {
            Err(e)
                if e.exact
                    && e.code == rpc::RESOURCE_NOT_FOUND
                    && e.data["sessionId"] == session =>
            {
                Ok(resident.take())
            }
            Err(e) if e.exact && e.code == protocol::INVALID_PARAMS => Ok(None),
            Err(e) => Err(self.refusal(&e, method)),
            Ok(_) => Ok(None),
        }
    }
}

#[derive(Default)]
pub(super) struct ResidentSetup {
    pub(super) pending: BTreeMap<u64, (String, Value, Option<wire::SystemHash>)>,
    pub(super) last_id: u64,
    pub(super) initialized: Option<Value>,
    pub(super) session: Option<String>,
    pub(super) resumed: bool,
    pub(super) models: ModelOptions,
    pub(super) system_hash: Option<wire::SystemHash>,
    pub(super) dialect: Dialect,
    foreground: Option<((u64, u64), String, wire::SystemHash)>,
}

impl ResidentSetup {
    pub(super) fn intent(&mut self, link: (u64, u64), body: &Value) {
        if body["kind"] == "foreground_prompt" {
            self.foreground = output::system_intent(body)
                .map(|(key, hash)| (link, output::prompt_action(key), hash));
        }
    }

    pub(super) fn request(
        &mut self,
        action: &Action,
        epoch: u64,
        expected: Option<&str>,
    ) -> Result<(), String> {
        let Some(Inbound::Request { id, method, params }) = rpc::parse(&action.raw) else {
            return Err("agy resident request is unreadable".into());
        };
        let id = id
            .as_u64()
            .filter(|id| *id > self.last_id && *id < (1_u64 << 53) - 32)
            .ok_or("agy resident request ids changed")?;
        if expected.is_none() && method == "session/prompt" {
            return Err("agy setup recovery found an admitted prompt".into());
        }
        let applied = self.foreground.as_ref().and_then(|(link, key, hash)| {
            (*link == (action.cause, epoch)
                && *key == action.key
                && action.rpc_id.as_ref().and_then(Value::as_u64) == Some(id))
            .then(|| hash.clone())
        });
        self.pending.insert(id, (method, params, applied));
        self.last_id = id;
        Ok(())
    }

    pub(super) fn inbound(&mut self, raw: &[u8]) -> Result<(), String> {
        match rpc::parse(raw) {
            Some(Inbound::Response { id, outcome }) => {
                let Some((method, params, applied)) = self.pending.remove(&id) else {
                    return Ok(());
                };
                let same_session = self
                    .session
                    .as_deref()
                    .is_some_and(|session| params["sessionId"] == session);
                if let Some(mut hash) = applied
                    && same_session
                    && method == "session/prompt"
                {
                    let confirmed = outcome
                        .is_ok_and(|reply| wire::parse_stop_reason(&reply).completed())
                        && serde_json::from_slice(raw)
                            .is_ok_and(|frame| rpc::exact_prompt_terminal(&frame));
                    if confirmed {
                        if hash.sections.is_empty()
                            && let Some(system) = params["prompt"][0]["text"]
                                .as_str()
                                .and_then(crate::services::agy_acp::request::envelope_system)
                            && Some(blake3::hash(system.as_bytes())) == hash.full
                        {
                            hash = wire::system_hash(system);
                        }
                        self.system_hash = Some(hash);
                    } else if let Some(previous) = &mut self.system_hash {
                        previous.full = None;
                        for (name, old) in &mut previous.sections {
                            if hash.sections.get(name) != Some(&*old) {
                                old.clear();
                            }
                        }
                        // New sections may have reached the session before cancellation too.
                        for name in hash.sections.into_keys() {
                            previous.sections.entry(name).or_default();
                        }
                    }
                    return Ok(());
                }
                let Ok(reply) = outcome else { return Ok(()) };
                match method.as_str() {
                    "initialize" => {
                        wire::parse_initialize(&reply)?;
                        self.dialect = Dialect::of_agent(&reply);
                        self.initialized = Some(reply);
                    }
                    "session/new" | "session/resume" => {
                        let session = if method == "session/new" {
                            wire::parse_session_id(&reply)?
                        } else {
                            protocol::parse_resume(&reply)?;
                            wire::parse_session_id(&params)?
                        };
                        if !self.dialect.is_session_id(&session) {
                            return Err("agy resident selector is invalid".into());
                        }
                        if self.session.as_ref() != Some(&session) {
                            self.models = ModelOptions::default();
                        }
                        let opened = self.dialect.opened_system(&params);
                        if method == "session/new" || !same_session || opened.is_some() {
                            self.system_hash = opened.map(wire::system_hash);
                        }
                        self.session = Some(session);
                        self.resumed = method == "session/resume";
                        self.models.update(&reply);
                    }
                    "session/set_config_option" if same_session => {
                        self.models.update(&reply);
                    }
                    _ => {}
                }
            }
            Some(Inbound::Notification { method, params }) if method == "session/update" => {
                if let Some(session) = self.session.as_deref()
                    && let Some(wire::SessionUpdate::Config(data)) =
                        wire::session_update(&params, session)
                {
                    self.models.update(data);
                }
            }
            _ => {}
        }
        Ok(())
    }
}
