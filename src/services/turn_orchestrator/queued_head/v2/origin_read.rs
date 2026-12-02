//! Origin lookups join an installed mailbox without resolving pending writes.
use super::origin::{Waiting, queue_paths, waiting_in, waiting_on_disk, waiting_origin};
use crate::services::turn_orchestrator::ChannelMailboxRegistry;
use poise::serenity_prelude::ChannelId;

pub async fn waiting_origin_confirmed(
    provider: &str,
    channel: u64,
    origin: &str,
) -> Result<Option<Waiting>, String> {
    let Some(mailbox) = ChannelMailboxRegistry::global_handle(ChannelId::new(channel))
        .filter(|mailbox| !mailbox.is_closed())
    else {
        let (provider, origin) = (provider.to_owned(), origin.to_owned());
        return tokio::task::spawn_blocking(move || waiting_origin(&provider, channel, &origin))
            .await
            .map_err(|error| error.to_string())?;
    };
    let mut unavailable = None;
    for (path, namespace) in queue_paths(provider, channel)? {
        let (owner_path, owner_namespace, name) =
            (path.clone(), namespace.clone(), origin.to_owned());
        let observed = mailbox
            .v2_read(move |owner| {
                let Some(owner) = owner.filter(|owner| owner.path == owner_path) else {
                    return Ok(None);
                };
                let view = owner.confirmed_view()?;
                if view.namespace.as_deref() != Some(owner_namespace.as_str()) {
                    return Err("queue namespace mismatch".into());
                }
                Ok(Some(waiting_in(view, &name)))
            })
            .await;
        let waiting = match observed {
            Ok(Some(waiting)) => Ok(waiting),
            Err(error) if !mailbox.is_closed() => Err(error),
            Ok(None) | Err(_) => {
                let name = origin.to_owned();
                tokio::task::spawn_blocking(move || waiting_on_disk(&path, &namespace, &name))
                    .await
                    .map_err(|error| error.to_string())?
            }
        };
        match waiting {
            Ok(Some(found)) => return Ok(Some(found)),
            Ok(None) => {}
            Err(error) => unavailable = Some(error),
        }
    }
    unavailable.map_or(Ok(None), Err)
}
