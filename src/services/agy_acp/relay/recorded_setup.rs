use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::agy_acp::relay::{self, idle::Activity};

#[derive(Default)]
pub(super) struct ResidentSetup {
    pub(super) last_id: u64,
    pub(super) initialized: Option<Value>,
    pub(super) session: Option<String>,
    pub(super) models: ModelOptions,
}

struct Scan {
    setup: ResidentSetup,
    pending: BTreeMap<u64, (String, Value)>,
    activity: Activity,
    ended: bool,
}

impl Scan {
    fn new() -> Self {
        Self {
            setup: ResidentSetup::default(),
            pending: BTreeMap::new(),
            activity: Activity::new(std::time::Instant::now()),
            ended: false,
        }
    }
    fn read(
        &mut self,
        prefix: &mut Prefix,
        end: u64,
        expected: Option<&str>,
    ) -> Result<(), String> {
        let now = std::time::Instant::now();
        let setup = &mut self.setup;
        while let Some(entry) = prefix.next_until(end).map_err(|error| error.to_string())? {
            self.activity.record(&entry.record, entry.span.start, now);
            match entry.record {
                Record::Accepted { action, .. } if action.direction == Direction::Request => {
                    let Some(Inbound::Request { id, method, params }) = rpc::parse(&action.raw)
                    else {
                        return Err("agy resident request is unreadable".into());
                    };
                    let id = id
                        .as_u64()
                        .filter(|id| *id > setup.last_id && *id < (1_u64 << 53) - 32)
                        .ok_or("agy resident request ids changed")?;
                    if expected.is_none() && method == "session/prompt" {
                        return Err("agy setup recovery found an admitted prompt".into());
                    }
                    self.pending.insert(id, (method, params));
                    setup.last_id = id;
                }
                Record::Inbound { raw } => match rpc::parse(&raw) {
                    Some(Inbound::Response { id, outcome }) => {
                        let Some((method, params)) = self.pending.remove(&id) else {
                            continue;
                        };
                        let Ok(reply) = outcome else { continue };
                        match method.as_str() {
                            "initialize" => {
                                wire::parse_initialize(&reply)?;
                                setup.initialized = Some(reply);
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
                    Some(Inbound::Notification { method, params })
                        if method == "session/update" =>
                    {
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
                    self.ended = true;
                }
                _ => {}
            }
        }

        Ok(())
    }

    fn selected(&self, expected: Option<&str>) -> bool {
        self.setup
            .session
            .as_deref()
            .is_none_or(|id| self.setup.initialized.is_some() && expected.is_none_or(|s| s == id))
    }
    fn condition(&self, expected: Option<&str>) -> Option<&'static str> {
        if self.ended {
            Some("relay_ended")
        } else if self
            .setup
            .session
            .as_deref()
            .zip(expected)
            .is_some_and(|(a, b)| a != b)
        {
            Some("session_mismatch")
        } else if !self.selected(expected) {
            Some("setup_incomplete")
        } else if !self.pending.is_empty() {
            Some("pending_rpc")
        } else if !self.activity.quiet() {
            Some("activity_not_quiet")
        } else {
            None
        }
    }
    fn report(
        &self,
        dir: &Path,
        header: &Header,
        expected: Option<&str>,
        condition: &str,
    ) -> String {
        let (writes, tools, incoming, outgoing, unreadable, setup_write_failed) =
            self.activity.diagnostics();
        let elapsed = [relay::LOG, "durable-end"]
            .into_iter()
            .find_map(|name| {
                std::fs::metadata(dir.join(name))
                    .ok()?
                    .modified()
                    .ok()?
                    .elapsed()
                    .ok()
            })
            .map(|d| d.as_millis() as u64);
        tracing::warn!(channel=header.destination,execution_nonce=%header.execution_nonce.simple(),condition,selected=self.selected(expected),quiet=self.activity.quiet(),pending=self.pending.len(),last_activity_elapsed_ms=elapsed,writes,tools,incoming,outgoing,unreadable,setup_write_failed,resident_session=self.setup.session.as_deref().unwrap_or("none"),expected_session=expected.unwrap_or("none"),"agy resident relay setup unsettled");
        condition.to_owned()
    }
}

pub(super) fn unavailable(launch: &RelayLaunch, expected: Option<&str>) -> String {
    Scan::new().report(
        launch.dir(),
        launch.header(),
        expected,
        if launch.reattached() {
            "socket_unavailable"
        } else {
            "cli_launch_failed"
        },
    )
}

impl RelayLaunch {
    fn resident_spec(record: &HostedExecution) -> Option<super::super::Spec> {
        Self::owned_spec(
            (
                &record.owner.runtime_root,
                &record.execution_nonce,
                &record.owner.owner_node,
            ),
            record.source_ref.initial_source.as_deref(),
        )
        .ok()
        .flatten()
        .filter(|spec| spec.header.destination.to_string() == record.owner.channel_id)
    }
    pub(crate) fn unadmitted_before_prompt(record: &HostedExecution) -> bool {
        Self::resident_spec(record).is_some_and(|spec| {
            relay::Relay::inspect_activity(&spec.dir, &spec.header, relay::idle::unadmitted)
                .unwrap_or(false)
        })
    }
    pub(crate) fn report_ended(record: &HostedExecution, expected: Option<&str>) {
        if let Some(spec) = Self::resident_spec(record) {
            let mut scan = Scan::new();
            if let Ok(mut prefix) = Prefix::open(&spec.dir, &spec.header)
                && let Ok(end) = prefix.durable_end()
            {
                let _ = scan.read(&mut prefix, end, expected);
            }
            scan.report(&spec.dir, &spec.header, expected, "relay_ended");
        }
    }
    pub(crate) async fn inspect_resident_setup(
        &self,
        expected: Option<&str>,
    ) -> Result<(), String> {
        let mut scan = Scan::new();
        let mut prefix = Prefix::open(self.dir(), self.header()).map_err(|e| e.to_string())?;
        let end = prefix.durable_end().map_err(|e| e.to_string())?;
        scan.read(&mut prefix, end, expected)?;
        let condition = if !scan.ended
            && !matches!(
                tokio::time::timeout(
                    Duration::from_secs(3),
                    relay::transport::connect(self.dir())
                )
                .await,
                Ok(Ok(_))
            ) {
            "socket_unavailable"
        } else if let Some(reason) = scan.condition(expected) {
            reason
        } else {
            return Ok(());
        };
        if condition == "session_mismatch" && scan.pending.is_empty() && scan.activity.quiet() {
            let _ = relay::retire_quiet(self.dir(), self.header().clone(), end).await;
        }
        Err(scan.report(self.dir(), self.header(), expected, condition))
    }
}

pub(super) async fn settle(
    launch: &RelayLaunch,
    driver: &mut Driver<'_>,
    expected: Option<&str>,
) -> Result<ResidentSetup, String> {
    let mut scan = Scan::new();
    let mut end = driver.controller.barrier().end;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        scan.read(&mut driver.prefix, end, expected)?;
        let Some(reason) = scan.condition(expected) else {
            return Ok(scan.setup);
        };
        let (_, _, _, _, unreadable, failed) = scan.activity.diagnostics();
        if matches!(reason, "pending_rpc" | "activity_not_quiet")
            && !unreadable
            && !failed
            && let Ok(Ok(next)) =
                tokio::time::timeout_at(deadline, driver.controller.after(end)).await
            && next > end
        {
            end = next;
            continue;
        }
        return Err(scan.report(launch.dir(), launch.header(), expected, reason));
    }
}
