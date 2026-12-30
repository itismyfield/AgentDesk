use std::path::{Path, PathBuf};
use std::process::Command;

use crate::services::platform::apply_binary_resolution;
use crate::services::tui_prompt_dedupe::binding_context::{CONTEXT_ENV, is_context_env};

use super::Launch;
use super::model::Settings;
use super::session_files::{Folder, profile_dir};

impl Launch {
    fn resolved_command(&self) -> Command {
        let mut command = Command::new(&self.program);
        if let Some(resolution) = &self.resolution {
            apply_binary_resolution(&mut command, resolution);
        }
        command
    }

    pub(super) fn resolved_env(&self) -> Vec<(String, String)> {
        let command = self.resolved_command();
        let resolved = command.get_envs().filter_map(|(key, value)| {
            let key = key.to_string_lossy().into_owned();
            let kept = !self.unset_env.contains(&key);
            Some((key, value?.to_string_lossy().into_owned())).filter(|_| kept)
        });
        resolved.chain(self.env.iter().cloned()).collect()
    }

    pub(super) fn bound_env(&self, context: &Path) -> Vec<(String, String)> {
        let mut env = self.resolved_env();
        env.retain(|(key, _)| !is_context_env(key));
        env.push((CONTEXT_ENV.into(), context.to_string_lossy().into_owned()));
        env
    }

    pub(crate) fn provider_command(&self) -> Result<Command, String> {
        let mut command = self.resolved_command();
        for key in &self.unset_env {
            command.env_remove(key);
        }
        command.envs(self.env.iter().map(|(key, value)| (key, value)));
        crate::config::test_instance::environment::configure_child_command(&mut command)?;
        command.args(&self.args);
        Ok(command)
    }

    pub(crate) fn workspace_args(&self, provider: &str) -> Option<[String; 2]> {
        let kind = super::Dialect::named(provider)?.provider();
        crate::services::project_trust::overrides(&kind, &self.cwd)
    }

    pub(crate) fn screen_args(&self, provider: &str) -> Vec<String> {
        self.workspace_args(provider)
            .into_iter()
            .flatten()
            .chain(self.args.iter().cloned())
            .collect()
    }

    pub fn open_in(&mut self, folder: Folder) {
        self.args[super::ACP_ARGS.len() - 1] = folder.name().into();
    }

    pub fn on_screen(&mut self, conversation: Option<&str>, (model, effort): &Settings) {
        self.args = SCREEN_ARGS.map(str::to_owned).to_vec();
        let options = [
            ("--conversation", conversation),
            ("--model", model.as_deref()),
            ("--effort", effort.as_deref()),
        ];
        for (name, value) in options {
            let option = value.map(|value| [name.to_owned(), value.to_owned()]);
            self.args.extend(option.into_iter().flatten());
        }
        let signals = [
            ("AGY_CLI_OSC7501", "on"),
            ("AGY_CLI_OSC7501_MESSAGES", "brief"),
        ];
        self.env
            .extend(signals.map(|(key, value)| (key.to_owned(), value.to_owned())));
    }

    pub(super) fn data_folder(&self) -> Option<PathBuf> {
        let folder = match self.args.as_slice() {
            [first, ..] if first == SCREEN_ARGS[0] => Folder::Shared,
            [acp @ .., name] if acp == &super::ACP_ARGS[..3] => Folder::named(name)?,
            _ => return None,
        };
        Some(profile_of(&self.provider_command().ok()?)?.join(folder.name()))
    }
}

const SCREEN_ARGS: [&str; 2] = ["--no-server", "--dangerously-skip-permissions"];

fn profile_of(command: &Command) -> Option<PathBuf> {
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
    profile_dir(child_env)
}
