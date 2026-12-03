use std::path::Path;

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::{shadow::ShadowProvider, writer::binding::ChannelBindingLog};
use crate::services::tui_prompt_dedupe::{
    TuiRuntimeBinding, binding_context::PreparedIncarnation, pane_registration,
};

/// The source named by this launch or by a verified attach.
pub struct CreatedInputSource<'a> {
    pub channel: u64,
    pub owner: &'a str,
    pub nonce: &'a str,
    pub session: &'a str,
    pub transcript: &'a Path,
    pub launch: Option<&'a PreparedIncarnation>,
}

impl CreatedInputSource<'_> {
    fn has_bound(&self) -> Result<bool, String> {
        let log = ChannelBindingLog::new(self.channel, ShadowProvider::Claude);
        match log.current_bound(self.owner, self.nonce)? {
            Some((_, target)) if target.session_path() == (self.session, self.transcript) => {
                Ok(true)
            }
            Some(_) => Err("created input source changed".into()),
            None => Ok(false),
        }
    }

    pub(super) fn require_bound(&self) -> Result<(), String> {
        self.has_bound()?
            .then_some(())
            .ok_or_else(|| "created input binding unavailable".into())
    }

    pub(super) fn prepare_tmux(&self) -> Result<(), String> {
        let launch = self
            .launch
            .ok_or("created tmux input has no launch evidence")?;
        crate::services::tmux_common::with_tmux_source_authority(self.owner, |authority| {
            let binding = TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: self
                    .transcript
                    .to_str()
                    .ok_or("created transcript path unreadable")?
                    .into(),
                session_id: Some(self.session.into()),
                last_offset: std::fs::metadata(self.transcript).map_or(0, |meta| meta.len()),
                relay_output_path: None,
                input_fifo_path: None,
                relay_last_offset: None,
            };
            pane_registration::prepare_created_claude_pane(
                authority,
                self.channel,
                binding,
                launch,
                self.nonce,
                || self.has_bound(),
            )?;
            self.require_bound()
        })
    }
}
