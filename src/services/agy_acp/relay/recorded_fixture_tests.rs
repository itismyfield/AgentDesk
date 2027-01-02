use super::{RecordedObserver, RecordedRequest, RelayLaunch};
use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, test_support::owner};
use crate::services::agy_acp::plan::{RecordedStdio, RelayCore};
use crate::services::agy_acp::relay::{Header, Relay};
use crate::services::agy_acp::relay::{Prefix, Record, output};
use crate::services::hosted_launch::HostedLaunchEndpoint;
use crate::services::provider::CancelToken;
use crate::services::session_host::ServerWitness;
use crate::services::tui_o::store::agy_delivery::TurnKey;
use crate::test_support::wait::WAIT_CAP;
use serde_json::Value;
use std::num::NonZeroU64;
use std::path::Path;
use std::process::Stdio;
use uuid::Uuid;

#[derive(Default)]
pub struct Observation {
    pub recover: bool,
    pub routine_retry: bool,
    pub refuse_bind: bool,
    pub bound: Option<String>,
    pub ready: bool,
    pub terminal: Option<String>,
    pub written: Option<std::sync::Arc<tokio::sync::Notify>>,
}

impl RecordedObserver for Observation {
    fn typing_bot(&self) -> Option<&str> {
        Some("fixture")
    }

    fn may_recover(&self) -> bool {
        self.recover
    }

    fn routine_answer_retry(&self) -> bool {
        self.routine_retry
    }

    async fn discard(&mut self, selector: &str) -> Result<(), String> {
        if self.bound.as_deref() != Some(selector) {
            return Err("fixture selector changed".into());
        }
        self.bound = None;
        Ok(())
    }

    async fn bind(&mut self, session: &str) -> Result<(), String> {
        if self.refuse_bind {
            return Err("fixture bind refused".into());
        }
        self.bound = Some(session.into());
        Ok(())
    }

    async fn ready(&mut self) -> Result<(), String> {
        self.ready = true;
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

pub struct TestRelay {
    pub launch: RelayLaunch,
    pub running: tokio::task::JoinHandle<std::io::Result<()>>,
    pub key: TurnKey,
}

impl TestRelay {
    pub fn reattach(&mut self) {
        self.launch.command.clear();
    }

    pub fn plan() -> RecordedStdio {
        RecordedStdio {
            logical_channel: 41,
            core: Some(RelayCore {
                endpoint: HostedLaunchEndpoint {
                    execution_node: "test".into(),
                    config_key: "fixture".into(),
                    socket_addr: "/tmp/hosted-test.sock".into(),
                    session_name: "fixture".into(),
                },
                witness: Some(ServerWitness::for_test(1)),
            }),
            owner: HostedOwner {
                provider: "antigravity".into(),
                ..owner("41")
            },
            identity: SessionIdentityKind::DiscordChannel,
            execution_nonce: Uuid::new_v4(),
        }
    }

    pub fn scripted(root: &Path, script: &str, args: impl IntoIterator<Item = String>) -> Self {
        Self::scripted_on(41, root, script, args)
    }

    pub fn scripted_on(
        channel: u64,
        root: &Path,
        script: &str,
        args: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut plan = Self::plan();
        plan.owner.channel_id = channel.to_string();
        plan.logical_channel = channel;
        Self::start_approved(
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
            plan,
            None,
        )
    }

    pub fn start(root: &Path, provider: &crate::services::agy_acp::Launch) -> Self {
        Self::start_approved(root, provider, Self::plan(), None)
    }

    pub fn start_approved(
        root: &Path,
        provider: &crate::services::agy_acp::Launch,
        plan: RecordedStdio,
        lane_review: Option<bool>,
    ) -> Self {
        let channel = plan.owner.channel_id.parse().unwrap();
        let mut header = Header::new(channel, plan.execution_nonce, "fixture".into());
        header.owner_node = Some(plan.owner.owner_node.clone());
        header.lane_review = lane_review;
        let dir = root.join("relay");
        #[cfg(unix)]
        let lifetime = super::lifetime_lock(root).unwrap();
        #[cfg(unix)]
        lifetime.lock_shared().unwrap();
        let relay = Relay::create(&dir, header.clone()).unwrap();
        let child = tokio::process::Command::new(&provider.program)
            .args(&provider.args)
            .envs(provider.env.iter().cloned())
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
                profile: provider.data_folder(),
                defer_replace: false,
                screen: None,
            },
            running: tokio::spawn(async move {
                #[cfg(unix)]
                let _lifetime = lifetime;
                relay.run(child).await
            }),
            key: TurnKey {
                destination: NonZeroU64::new(channel).unwrap(),
                id: NonZeroU64::new(19).unwrap(),
                nonce: Uuid::new_v4(),
            },
        }
    }

    pub fn request<'a>(&self, cancel: Option<&'a CancelToken>) -> RecordedRequest<'a> {
        RecordedRequest {
            key: self.key,
            prompt: "original",
            system: None,
            model: None,
            effort: None,
            cswap_account: None,
            fast: None,
            resume: None,
            cancel,
            budget: WAIT_CAP,
        }
    }

    pub fn accepted(&self, method: &str) -> usize {
        self.params(method).len()
    }

    pub fn params(&self, method: &str) -> Vec<Value> {
        let mut prefix = Prefix::open(self.launch.dir(), self.launch.header()).unwrap();
        let end = prefix.durable_end().unwrap();
        let mut params = Vec::new();
        while let Some(entry) = prefix.next_until(end).unwrap() {
            if let Record::Accepted { action, .. } = entry.record {
                let frame: Value = serde_json::from_slice(&action.raw).unwrap();
                if frame["method"] == method {
                    params.push(frame["params"].clone());
                }
            }
        }
        params
    }
}

impl Drop for TestRelay {
    fn drop(&mut self) {
        self.running.abort();
    }
}

pub struct Seen<F>(pub F);

impl<F: FnMut(&output::RecordedPrompt) + Send> RecordedObserver for Seen<F> {
    fn steering_enabled(&self) -> bool {
        true
    }
    async fn discard(&mut self, _: &str) -> Result<(), String> {
        unreachable!()
    }
    async fn bind(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
    async fn observed(&mut self, prompt: &output::RecordedPrompt) -> Result<(), String> {
        (self.0)(prompt);
        Ok(())
    }
}

pub fn snapshot(relay: &TestRelay, key: TurnKey) -> output::RecordedPrompt {
    output::recorded_prompt(relay.launch.dir(), relay.launch.header(), key)
        .unwrap()
        .unwrap()
}

pub fn response_id(raw: &[u8]) -> Option<u64> {
    use crate::services::agy_acp::rpc::{Inbound, parse};
    match parse(raw)? {
        Inbound::Response { id, .. } => Some(id),
        _ => None,
    }
}
