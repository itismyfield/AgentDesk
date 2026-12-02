use super::*;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

/// Rechecks this channel's earlier native records after its owner is installed. An earlier
/// pane can remain alive across startup without holding a proven no-key attempt open.
pub async fn retry_owner_no_key(
    shared: &Arc<SharedData>,
    handle: &ChannelMailboxHandle,
    channel: ChannelId,
    namespace: &str,
    history: &Registry,
) -> Result<(), String> {
    if shared.provider != ProviderKind::Claude {
        return Ok(());
    }
    let (ack, rx) = oneshot::channel();
    shared
        .turn_finalizer
        .tx
        .send(FinalizeMsg::NativeInputs { channel, ack })
        .map_err(|_| "native boot actor unavailable")?;
    let (_, inputs) = rx.await.map_err(|_| "native boot inputs reply lost")?;
    let mut settled = Vec::new();
    for input in inputs.into_iter().filter(|input| {
        !input.settled
            && input.record.namespace == namespace
            && input.record.settlement.ticket.channel_id == channel.get()
            && can_prove_not_sent(&input.record)
    }) {
        if let Some(persisted) = input.reprove(handle, history).await? {
            settled.push(persisted);
        }
    }
    if settled.is_empty() {
        return Ok(());
    }
    BootInputs::send(settled, RestoreStep::NotSent, shared).await
}

impl RestoredInput {
    async fn reprove(
        self,
        handle: &ChannelMailboxHandle,
        history: &Registry,
    ) -> Result<Option<Self>, String> {
        let (namespace, ticket) = self.identity();
        let (key, expected, history) = (ticket.key.clone(), namespace.to_owned(), history.clone());
        let include_rolled_back =
            crate::services::claude_tui::owner_input::pre_key_hold_enabled(ticket.channel_id);
        let proved = handle
            .v2_read(move |owner| {
                Ok(owner.is_some_and(|owner| {
                    owner.snapshot.namespace.as_deref() == Some(expected.as_str())
                        && owner.proves_not_sent(&key, include_rolled_back)
                }))
            })
            .await?;
        tokio::task::spawn_blocking(move || {
            let persisted = self.refreshed(&history)?;
            if !can_prove_not_sent(&persisted.record) {
                return Ok(None);
            }
            if persisted
                .record
                .settlement
                .extra
                .get("not_sent")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                return Ok(Some(persisted));
            }
            if proved {
                let (namespace, ticket) = persisted.identity();
                history.native_not_sent_blocking(namespace, ticket)?;
                return Ok(Some(persisted));
            }
            Ok(None)
        })
        .await
        .map_err(|error| error.to_string())?
    }

    pub(super) fn confirm_not_sent(&mut self, history: &Registry) -> Result<(), String> {
        self.record.settlement = history
            .try_native_settlement(&self.record.namespace, &self.record.settlement.ticket)?;
        if !can_prove_not_sent(&self.record)
            || self
                .record
                .settlement
                .extra
                .get("not_sent")
                .and_then(|v| v.as_bool())
                != Some(true)
        {
            return Err("native boot no-key settlement unavailable".into());
        }
        self.proof()?;
        self.settled = true;
        Ok(())
    }
}
