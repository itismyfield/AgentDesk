use std::ffi::{OsStr, OsString};
use std::process::Command;

use crate::config::test_instance::environment;
use crate::services::platform::BinaryResolution;

#[derive(Clone, PartialEq, Eq)]
pub struct ClaudeBinary {
    program: OsString,
}

impl std::fmt::Debug for ClaudeBinary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ClaudeBinary(..)")
    }
}

pub(crate) struct ClaudeSeal {
    _private: (),
}

impl ClaudeBinary {
    pub(crate) fn from_resolution(resolution: &BinaryResolution) -> Option<Self> {
        resolution.resolved_path.as_ref().map(|path| Self {
            program: OsString::from(path),
        })
    }

    pub fn resolve() -> Result<(Self, BinaryResolution), String> {
        let resolution =
            crate::services::platform::binary_resolver::resolve_claude_binary_sealed(ClaudeSeal {
                _private: (),
            });
        let binary = Self::from_resolution(&resolution)
            .ok_or_else(|| "Claude CLI not found. Is Claude CLI installed?".to_string())?;
        Ok((binary, resolution))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn from_fixture_path(program: &str) -> Self {
        Self {
            program: program.into(),
        }
    }

    fn program(&self) -> &OsStr {
        &self.program
    }

    pub(crate) fn append_shell_escaped_to(&self, output: &mut String) {
        output.push_str(&crate::services::process::shell_escape(
            self.program.to_string_lossy().as_ref(),
        ));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExecutionPurpose {
    VersionProbe,
    Simple,
    Agents,
}

impl ExecutionPurpose {
    fn allowed_in_opt_in(self, command: &Command) -> Result<bool, String> {
        if self != Self::Agents {
            return Ok(self == Self::VersionProbe);
        }
        let Some(home) = environment::provider_home("claude")? else {
            return Ok(false);
        };
        Ok(command
            .get_envs()
            .any(|(key, value)| key == "CLAUDE_CONFIG_DIR" && value == Some(home.as_os_str())))
    }
}

pub struct ClaudeCommandBuilder {
    command: Command,
    purpose: ExecutionPurpose,
}

impl ClaudeCommandBuilder {
    fn build(
        program: impl AsRef<OsStr>,
        resolution: &BinaryResolution,
        purpose: ExecutionPurpose,
    ) -> Self {
        let mut command = Command::new(program);
        crate::services::platform::apply_binary_resolution(&mut command, resolution);
        Self { command, purpose }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_simple_for_test(binary: &ClaudeBinary, resolution: &BinaryResolution) -> Self {
        Self::for_simple(binary, resolution)
    }

    pub(crate) fn for_simple(binary: &ClaudeBinary, resolution: &BinaryResolution) -> Self {
        Self::build(binary.program(), resolution, ExecutionPurpose::Simple)
    }

    pub fn for_agents(binary: &ClaudeBinary, resolution: &BinaryResolution) -> Self {
        Self::build(binary.program(), resolution, ExecutionPurpose::Agents)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_resolved_version_probe_for_test(
        binary: &ClaudeBinary,
        resolution: &BinaryResolution,
    ) -> Self {
        Self::for_resolved_version_probe(binary, resolution)
    }

    pub(crate) fn for_resolved_version_probe(
        binary: &ClaudeBinary,
        resolution: &BinaryResolution,
    ) -> Self {
        Self::build(binary.program(), resolution, ExecutionPurpose::VersionProbe)
    }

    pub fn command_mut(&mut self) -> &mut Command {
        &mut self.command
    }

    pub fn into_command(self) -> Result<Command, String> {
        if environment::claude_login_enabled_checked()?
            && !self.purpose.allowed_in_opt_in(&self.command)?
        {
            return Err("test instance Claude execution purpose rejected".into());
        }
        Ok(self.command)
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, ExecutionPurpose};

    #[test]
    fn opt_in_allowlist_denies_a_future_purpose() {
        let command = Command::new("claude");
        assert!(
            ExecutionPurpose::VersionProbe
                .allowed_in_opt_in(&command)
                .unwrap()
        );
        for purpose in [ExecutionPurpose::Simple, ExecutionPurpose::Agents] {
            assert!(!purpose.allowed_in_opt_in(&command).unwrap(), "{purpose:?}");
        }
    }
}
