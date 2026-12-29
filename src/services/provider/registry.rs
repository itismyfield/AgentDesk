use super::CancelToken;
use crate::services::platform::with_provider_execution_context;
use crate::services::provider_auth::ProviderAuthSpec;
use crate::services::provider_cli::ProviderExecutionContext;
use std::sync::Arc;
use std::time::Duration;

use crate::domain::provider::{
    CLAUDE_AUTH_CHECK, CODEX_AUTH_CHECK, ProviderDescriptor, ProviderExecutionAdapter,
    ProviderKind, provider_catalog,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderRegistryEntry {
    descriptor: &'static ProviderDescriptor,
    pub auth: ProviderAuthSpec,
}

impl std::ops::Deref for ProviderRegistryEntry {
    type Target = ProviderDescriptor;
    fn deref(&self) -> &ProviderDescriptor {
        self.descriptor
    }
}

const CLAUDE_AUTH_PATHS: &[&str] = &["~/.claude/.credentials.json"];
const CLAUDE_AUTH_ENV: &[&str] = &["ANTHROPIC_API_KEY"];
const CODEX_AUTH_PATHS: &[&str] = &["~/.codex/auth.json"];
const CODEX_AUTH_ENV: &[&str] = &["OPENAI_API_KEY"];
const PROVIDER_REGISTRY: &[ProviderRegistryEntry] = &[
    ProviderRegistryEntry {
        descriptor: &provider_catalog()[0],
        auth: ProviderAuthSpec {
            credential_paths: CLAUDE_AUTH_PATHS,
            env_keys: CLAUDE_AUTH_ENV,
            auth_check_argv: Some(CLAUDE_AUTH_CHECK),
        },
    },
    ProviderRegistryEntry {
        descriptor: &provider_catalog()[1],
        auth: ProviderAuthSpec {
            credential_paths: CODEX_AUTH_PATHS,
            env_keys: CODEX_AUTH_ENV,
            auth_check_argv: Some(CODEX_AUTH_CHECK),
        },
    },
    ProviderRegistryEntry {
        descriptor: &provider_catalog()[2],
        auth: ProviderAuthSpec {
            credential_paths: &[],
            env_keys: &[],
            auth_check_argv: None,
        },
    },
];

pub fn provider_registry() -> &'static [ProviderRegistryEntry] {
    PROVIDER_REGISTRY
}

pub fn supported_provider_ids() -> Vec<&'static str> {
    provider_registry().iter().map(|entry| entry.id).collect()
}

pub fn intern_provider_id(raw: &str) -> Option<&'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    provider_registry()
        .iter()
        .find(|entry| entry.matches_id_or_alias(&normalized))
        .map(|entry| entry.id)
}

pub(super) fn resolve_kind_runtime_path(kind: &ProviderKind) -> Option<String> {
    match kind {
        ProviderKind::Claude => {
            crate::services::platform::resolve_provider_binary("claude").resolved_path
        }
        ProviderKind::Codex => crate::services::codex::resolve_codex_path(),
        ProviderKind::Antigravity => crate::services::platform::resolve_agy_binary().resolved_path,
        ProviderKind::Unsupported(_) => None,
    }
}

pub struct SimpleExecution {
    entry: ProviderRegistryEntry,
    #[cfg(any(test, feature = "test-support"))]
    command: Option<std::process::Command>,
}

impl ProviderRegistryEntry {
    pub fn simple_execution(self) -> SimpleExecution {
        SimpleExecution {
            entry: self,
            #[cfg(any(test, feature = "test-support"))]
            command: None,
        }
    }
}

impl SimpleExecution {
    pub async fn run(
        self,
        prompt: String,
        timeout: Duration,
        stage_label: String,
        context: Option<ProviderExecutionContext>,
        cancel: Arc<CancelToken>,
    ) -> Result<String, String> {
        let token = Arc::clone(&cancel);
        let mut handle = tokio::task::spawn_blocking(move || {
            let run = || self.execute(&prompt, token);
            match context {
                Some(context) => with_provider_execution_context(context, run),
                None => run(),
            }
        });

        tokio::select! {
            joined = &mut handle => joined.map_err(|e| format!("Task join error: {e}"))?,
            _ = tokio::time::sleep(timeout) => {
                cancel.cancel_with_tmux_cleanup();
                let _ = tokio::time::timeout(Duration::from_secs(3), &mut handle).await;
                Err(format!("{stage_label} timed out after {}s", timeout.as_secs()))
            }
        }
    }

    fn execute(self, prompt: &str, token: Arc<CancelToken>) -> Result<String, String> {
        match self.entry.execution_adapter {
            ProviderExecutionAdapter::Claude => {
                crate::services::claude::execute_command_simple_cancellable(prompt, Some(token))
            }
            ProviderExecutionAdapter::Codex => {
                crate::services::codex::execute_command_simple_cancellable(prompt, Some(token))
            }
            ProviderExecutionAdapter::StreamJsonCli(_) => {
                Err("Antigravity requires a registered ACP channel".into())
            }
            #[cfg(any(test, feature = "test-support"))]
            ProviderExecutionAdapter::SimpleCli { .. } => self.run_injected(prompt, token),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn run_injected(self, prompt: &str, token: Arc<CancelToken>) -> Result<String, String> {
        use crate::services::process::{
            configure_child_process_group, run_simple_cancellable_command,
        };
        use std::process::Stdio;
        let mut command = self.command.ok_or("missing test CLI")?;
        configure_child_process_group(&mut command);
        command
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = run_simple_cancellable_command(
            command,
            Some(token),
            Some(prompt),
            self.entry.id,
            "Failed to read CLI output",
        )?;
        if !output.status.success() {
            return Err(format!("{} exited with {}", self.entry.id, output.status));
        }
        let text = std::str::from_utf8(&output.stdout).map_err(|error| error.to_string())?;
        let mut replies = text.lines().map(str::trim).filter(|line| !line.is_empty());
        let first = replies.next().ok_or("missing final reply")?;
        if replies.any(|reply| reply != first) {
            return Err("conflicting final replies".into());
        }
        Ok(first.to_owned())
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixture {
    use super::*;
    use crate::domain::provider::{
        ProviderDefaultBehavior, ProviderReadinessAdapter, SessionFeatures,
    };

    const UNAVAILABLE: &str = "이 AI는 단일 요청만 처리합니다.";
    pub const fn descriptor(resume: bool, attachments: bool) -> ProviderDescriptor {
        let adapter = ProviderExecutionAdapter::SimpleCli {
            resume,
            attachments,
        };
        ProviderDescriptor {
            id: adapter.provider_id(),
            aliases: &[],
            display_name: "Limited CLI",
            channel_suffix: None,
            default_channel_provider: false,
            capabilities: adapter.supported_capabilities(),
            execution_adapter: adapter,
            session_features: SessionFeatures {
                transcript: Err(UNAVAILABLE),
                effort: Err(UNAVAILABLE),
                compact: Err(UNAVAILABLE),
                resume: if resume {
                    Ok(crate::domain::provider::SessionFile::Projects)
                } else {
                    Err("이 AI는 대화를 저장하지 않아 이전 대화를 재개할 수 없어요.")
                },
                fast: Err(UNAVAILABLE),
                usage: Err(UNAVAILABLE),
                thinking: Err(UNAVAILABLE),
            },
            readiness_adapter: ProviderReadinessAdapter::SimpleCli,
            default_behavior: ProviderDefaultBehavior {
                resume_without_reset: false,
                runtime_model: None,
                source_label: "test",
            },
            default_context_window: 0,
            context_window_known: false,
            supports_restricted_tool_policy: false,
            supports_tui_hosting: false,
            system_prompt_transport: "none",
        }
    }
    pub const fn registration(descriptor: &'static ProviderDescriptor) -> ProviderRegistryEntry {
        ProviderRegistryEntry {
            descriptor,
            auth: ProviderAuthSpec {
                credential_paths: &[],
                env_keys: &[],
                auth_check_argv: None,
            },
        }
    }
    pub const LIMITED_DESCRIPTOR: ProviderDescriptor = descriptor(false, false);
    pub const LIMITED: ProviderRegistryEntry = registration(&LIMITED_DESCRIPTOR);

    impl ProviderRegistryEntry {
        pub fn with_command(
            self,
            input: Option<crate::domain::provider::ProviderInput>,
            prepare: impl FnOnce() -> std::process::Command,
        ) -> crate::domain::provider::Feature<SimpleExecution> {
            if !matches!(
                self.execution_adapter,
                ProviderExecutionAdapter::SimpleCli { .. }
            ) {
                return Err("test command requires a simple CLI registration");
            }
            if let Some(input) = input {
                self.require(input)?;
            }
            Ok(SimpleExecution {
                entry: self,
                command: Some(prepare()),
            })
        }
    }
}
