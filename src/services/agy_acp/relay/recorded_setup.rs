use super::*;
use crate::services::agy_acp::dialect::Dialect;

pub(super) async fn bounded_setup<T>(
    header: &Header,
    deadline: Instant,
    setup: oneshot::Receiver<()>,
    forward: impl Future<Output = T>,
) -> Option<T> {
    tokio::pin!(forward);
    tokio::select! {
        biased;
        result = &mut forward => Some(result),
        Ok(()) = setup => Some(forward.await),
        _ = tokio::time::sleep_until(deadline) => {
            if recorded_state(header.destination).is_some_and(|turn|
                turn.execution == header.execution_nonce && turn.permission_pending) {
                Some(forward.await)
            } else {
                None
            }
        },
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

pub(super) fn recovery_cancel(cancel: Option<&Arc<CancelToken>>) -> Arc<CancelToken> {
    cancel
        .cloned()
        .unwrap_or_else(|| Arc::new(CancelToken::new()))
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

#[derive(Default)]
pub(super) struct ResidentSetup {
    pub(super) pending: BTreeMap<u64, (String, Value, Option<blake3::Hash>)>,
    pub(super) last_id: u64,
    pub(super) initialized: Option<Value>,
    pub(super) session: Option<String>,
    pub(super) models: ModelOptions,
    pub(super) system_hash: Option<blake3::Hash>,
    pub(super) dialect: Dialect,
    foreground: Option<((u64, u64), String, blake3::Hash)>,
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
            .then_some(*hash)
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
                if let Some(hash) = applied
                    && same_session
                    && method == "session/prompt"
                {
                    let confirmed = outcome
                        .is_ok_and(|reply| wire::parse_stop_reason(&reply).completed())
                        && serde_json::from_slice(raw)
                            .is_ok_and(|frame| rpc::exact_prompt_terminal(&frame));
                    self.system_hash = confirmed.then_some(hash);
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
                        self.system_hash =
                            self.dialect.opened_system(&params).map(wire::system_hash);
                        self.session = Some(session);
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
