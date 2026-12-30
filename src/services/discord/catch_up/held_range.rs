use poise::serenity_prelude::Message;

use super::api::FetchError;
use super::{CATCH_UP_FETCH_LIMIT, CatchUpFetchRequest};

pub(super) async fn complete<Fut>(
    mut fetch: impl FnMut(CatchUpFetchRequest) -> Fut + Send,
    mut messages: Vec<Message>,
) -> Result<Vec<Message>, FetchError>
where
    Fut: Future<Output = Result<Vec<Message>, FetchError>> + Send,
{
    if messages.len() < usize::from(CATCH_UP_FETCH_LIMIT) {
        return Ok(messages);
    }
    let mut cursor = messages
        .iter()
        .map(|message| message.id.get())
        .max()
        .unwrap_or_default();
    let upper = fetch(CatchUpFetchRequest::new(1))
        .await?
        .iter()
        .map(|message| message.id.get())
        .max()
        .ok_or_else(|| "held range latest-message snapshot was empty".to_owned())?
        .max(cursor);
    while cursor < upper {
        let mut page = fetch(CatchUpFetchRequest::new(CATCH_UP_FETCH_LIMIT).after(cursor)).await?;
        let full = page.len() >= usize::from(CATCH_UP_FETCH_LIMIT);
        page.retain(|message| message.id.get() <= upper);
        let Some(next) = page.iter().map(|message| message.id.get()).max() else {
            break;
        };
        if next <= cursor {
            return Err("held range After page made no cursor progress"
                .to_owned()
                .into());
        }
        cursor = next;
        messages.extend(page);
        if !full {
            break;
        }
    }
    Ok(messages)
}
