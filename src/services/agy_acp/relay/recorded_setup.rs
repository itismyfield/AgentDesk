use super::*;

#[derive(Default)]
pub(super) struct ResidentSetup {
    pub(super) pending: BTreeMap<u64, (String, Value)>,
    pub(super) last_id: u64,
    pub(super) initialized: Option<Value>,
    pub(super) session: Option<String>,
    pub(super) models: ModelOptions,
}

impl ResidentSetup {
    pub(super) fn request(&mut self, raw: &[u8], expected: Option<&str>) -> Result<(), String> {
        let Some(Inbound::Request { id, method, params }) = rpc::parse(raw) else {
            return Err("agy resident request is unreadable".into());
        };
        let id = id
            .as_u64()
            .filter(|id| *id > self.last_id && *id < (1_u64 << 53) - 32)
            .ok_or("agy resident request ids changed")?;
        if expected.is_none() && method == "session/prompt" {
            return Err("agy setup recovery found an admitted prompt".into());
        }
        self.pending.insert(id, (method, params));
        self.last_id = id;
        Ok(())
    }

    pub(super) fn inbound(&mut self, raw: &[u8]) -> Result<(), String> {
        match rpc::parse(raw) {
            Some(Inbound::Response { id, outcome }) => {
                let Some((method, params)) = self.pending.remove(&id) else {
                    return Ok(());
                };
                let Ok(reply) = outcome else { return Ok(()) };
                match method.as_str() {
                    "initialize" => {
                        wire::parse_initialize(&reply)?;
                        self.initialized = Some(reply);
                    }
                    "session/new" | "session/resume" => {
                        let session = if method == "session/new" {
                            wire::parse_session_id(&reply)?
                        } else {
                            protocol::parse_resume(&reply)?;
                            wire::parse_session_id(&params)?
                        };
                        if !session_files::is_native_session_id(&session) {
                            return Err("agy resident selector is invalid".into());
                        }
                        if self.session.as_ref() != Some(&session) {
                            self.models = ModelOptions::default();
                        }
                        self.session = Some(session);
                        self.models.update(&reply);
                    }
                    "session/set_config_option"
                        if self
                            .session
                            .as_deref()
                            .is_some_and(|session| params["sessionId"] == session) =>
                    {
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
