use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedOwner};
use crate::domain::provider_auth_profile::ProviderAuthOverlay;
use crate::services::claude::hosted_turn::{AttachRequest, HostedTurn, HostedTurnPorts};
use crate::services::claude_tui::hook_server::HookEvent;
use crate::services::hosted_launch::HostedLaunchEndpoint;
use crate::services::provider::ProviderKind;
use std::sync::Arc;
use tokio::sync::broadcast;

#[test]
fn test_instance_claude_hosted_default_profile_refuses_before_launch_subscription() {
    crate::services::provider_auth_profile::instance_env_tests::with_instance(
        concat!(
            module_path!(),
            "::test_instance_claude_hosted_default_profile_refuses_before_launch_subscription"
        ),
        || {
            struct Ports;
            impl HostedTurnPorts for Ports {
                fn child(
                    &self,
                    turn: &crate::services::claude::hosted_turn::HostedTurn<'_>,
                    nonce: &str,
                ) -> Result<
                    Option<Arc<dyn crate::services::claude::hosted_turn::ChildExecution>>,
                    String,
                > {
                    crate::services::claude::hosted_turn::child::of(turn, nonce)
                }

                fn owner_port(&self) -> crate::services::hosted_launch::OwnerPort {
                    crate::services::discord::SESSION_OWNER_PORT
                }
                fn hook_events(&self) -> broadcast::Receiver<HookEvent> {
                    panic!("default profile must refuse before launch subscription")
                }
                fn attach(&self, _: &AttachRequest<'_>) -> Result<bool, String> {
                    panic!("default profile must never attach")
                }
                fn confirm_bound(
                    &self,
                    _: &HostedOwner,
                    _: &HostedExecution,
                    _: crate::services::claude::hosted_turn::Confirmed<'_>,
                ) -> Result<(), String> {
                    panic!("default profile must never bind")
                }
                fn auth_overlay(&self, _: &str) -> Result<ProviderAuthOverlay, String> {
                    Ok(ProviderAuthOverlay::default_for(ProviderKind::Claude))
                }
            }
            let instance = crate::config::test_instance::current().unwrap().unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let pool = sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://unused@127.0.0.1:1/unused")
                .unwrap();
            runtime.block_on(pool.close());
            let turn = HostedTurn {
                pool: &pool,
                owner: HostedOwner {
                    provider: "claude".into(),
                    discord_token_hash: "synthetic".into(),
                    channel_id: "41".into(),
                    logical_key: format!("{}-claude-hosted-env", instance.tmux.prefix),
                    owner_node: instance.instance_id.clone(),
                    runtime_root: instance.root.display().to_string(),
                },
                channel_id: 41,
                endpoint: HostedLaunchEndpoint {
                    execution_node: instance.instance_id.clone(),
                    config_key: instance.core.endpoint_key.clone(),
                    socket_addr: instance.core.socket.display().to_string(),
                    session_name: instance.core.session.clone(),
                },
                row: None,
                prompt: "scope prompt",
                working_dir: instance.root.to_str().unwrap(),
                session_id: None,
                force_fresh: true,
                system_prompt: None,
                model: None,
                effort: None,
                fast_mode: None,
                hook_endpoint: Some("http://127.0.0.1:9".into()),
                cancel: None,
            };
            assert_eq!(
                crate::services::session_host::hosted_turn_launch::claude(
                    turn,
                    crate::services::session_host::HostKind::HerdrCore,
                    None,
                    &Ports,
                    std::sync::mpsc::channel().0
                )
                .err()
                .as_deref(),
                Some("hosted launch auth_overlay: test instance host declaration rejected")
            );
        },
    );
}
