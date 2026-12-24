use std::path::PathBuf;
use std::process::Command;

use crate::services::platform::apply_binary_resolution;

use super::Launch;

impl Launch {
    pub(crate) fn provider_command(&self) -> Result<Command, String> {
        let mut command = Command::new(&self.program);
        if let Some(resolution) = &self.resolution {
            apply_binary_resolution(&mut command, resolution);
        }
        for key in &self.unset_env {
            command.env_remove(key);
        }
        command.envs(self.env.iter().map(|(key, value)| (key, value)));
        crate::config::test_instance::environment::configure_child_command(&mut command)?;
        command.args(&self.args);
        Ok(command)
    }

    pub(super) fn transcript_profile(&self) -> Option<PathBuf> {
        transcript_profile(&self.provider_command().ok()?)
    }
}

fn transcript_profile(command: &Command) -> Option<PathBuf> {
    if !command.get_args().eq(super::ACP_ARGS) {
        return None;
    }
    let child_env = |key: &str| match command.get_envs().find(|(name, _)| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(key)
        } else {
            *name == key
        }
    }) {
        Some((_, value)) => value.map(ToOwned::to_owned),
        None if crate::config::test_instance::requested() => None,
        None => std::env::var_os(key),
    };
    if ["GEMINI_HOME", "GEMINI_CLI_HOME"]
        .into_iter()
        .any(|key| child_env(key).is_some_and(|value| !value.is_empty()))
    {
        return None;
    }
    let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = PathBuf::from(child_env(home_key)?);
    home.is_absolute().then(|| home.join(".gemini"))
}
