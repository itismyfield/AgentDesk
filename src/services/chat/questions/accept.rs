use std::sync::Arc;

use super::prompt::Answer;
use super::record::{Card, FIELD, Row, State, WRITTEN};
use super::{Input, Press, Refused};
use crate::domain::channel::ChannelKind;
use crate::domain::ids::ChannelId;
use crate::services::channel_roles::config_projection::{binding_provider, find_channel_binding};
use crate::services::chat::settings::bot_settings_allow_channel;
use crate::services::chat::shared_state::TurnIo;
use crate::services::chat::{Error, SharedData};
use serde_json::Value;
use sqlx::PgPool;

pub(crate) const WRITTEN_UNITS: usize = 4000;

pub(crate) struct Access {
    pub(crate) shared: Arc<SharedData>,
    pub(crate) io: TurnIo,
}

#[derive(Debug, thiserror::Error)]
#[error("thread is closed")]
pub(crate) struct ClosedThread;

#[derive(Debug, thiserror::Error)]
#[error("person may not answer")]
pub(crate) struct NotAllowed;

impl SharedData {
    pub(crate) fn choice_access(self: &Arc<Self>, channel: ChannelId) -> Option<Access> {
        Some(Access {
            shared: self.clone(),
            io: self.turn_io(channel)?,
        })
    }
}

pub(crate) enum Reply {
    Button,
    Picked(Vec<String>),
    Written(String),
}

pub(crate) struct Ask<'a> {
    pub(crate) channel: ChannelId,
    pub(crate) user: u64,
    pub(crate) revision: u64,
    pub(crate) part: &'a str,
}

pub(crate) struct Place {
    pub(crate) guild: u64,
    pub(crate) parent: u64,
    pub(crate) agent: String,
}

pub(crate) async fn place(
    access: &Access,
    channel: ChannelId,
    provider: &str,
    user: Option<u64>,
) -> Result<Option<Place>, Error> {
    let Some(info) = access
        .io
        .channel(channel)
        .await?
        .filter(|c| c.id == channel)
    else {
        return Ok(None);
    };
    if info.closed {
        return Err(ClosedThread.into());
    }
    let parent = info.parent_id.filter(|_| info.kind == ChannelKind::Thread);
    let settings = access.shared.settings.read().await;
    if user.is_some_and(|id| !settings.allows_human_input(id)) {
        return Err(NotAllowed.into());
    }
    if settings.owner_user_id.is_none_or(|id| id == 0)
        || settings.provider.as_str() != provider
        || !(bot_settings_allow_channel(&settings, channel)
            || parent.is_some_and(|id| bot_settings_allow_channel(&settings, id)))
    {
        return Ok(None);
    }
    let Some(config) = crate::config::runtime_config_optional() else {
        return Ok(None);
    };
    let binding = |id| Some((id, find_channel_binding(&config, id, None)?));
    let bound = binding(channel).or_else(|| parent.and_then(binding));
    Ok(bound.and_then(|(id, (agent, name, config))| {
        (binding_provider(agent, name, config)? == settings.provider
            && settings
                .agent
                .as_deref()
                .is_none_or(|id| id.is_empty() || id.eq_ignore_ascii_case(&agent.id)))
        .then(|| Place {
            guild: info.guild_id,
            parent: id.get(),
            agent: agent.id.clone(),
        })
    }))
}

impl Card {
    pub(crate) async fn authorized(
        &self,
        access: &Access,
        channel: ChannelId,
        user: u64,
    ) -> Result<bool, Error> {
        Ok(self.channel == channel.get()
            && self.bot == access.shared.token_hash
            && self.guild.is_some()
            && self.guild
                == place(access, channel, &self.provider, Some(user))
                    .await?
                    .map(|place| place.guild))
    }
}

impl Row {
    pub(crate) async fn admit(&self, access: &Access, ask: Ask<'_>) -> Result<usize, Refused> {
        let card = &self.card;
        if card.channel != ask.channel.get() {
            return Err(Refused::Unknown);
        }
        if card.state != State::Open {
            return Err(Refused::Ended);
        }
        if card.revision != ask.revision {
            return Err(Refused::Changed);
        }
        let written = ask.part.strip_prefix(WRITTEN);
        let index = written.unwrap_or(ask.part).parse::<usize>();
        let index = index.map_err(|_| Refused::Invalid)?;
        let choice = card.prompt.choices.get(index).ok_or(Refused::Invalid)?;
        if (*choice == Answer::Write) != written.is_some() {
            return Err(Refused::Invalid);
        }
        match card.authorized(access, ask.channel, ask.user).await? {
            true if card.overdue() => Err(Refused::Expired),
            true => Ok(index),
            false => Err(Refused::Unknown),
        }
    }

    pub(crate) async fn take(
        &mut self,
        pool: &PgPool,
        (index, user): (usize, u64),
        reply: Reply,
        app: Option<&str>,
    ) -> Result<bool, Refused> {
        let selected = match (&self.card.prompt.choices[index], reply) {
            (Answer::Select(options), Reply::Picked(values)) if !values.is_empty() => {
                let mut labels = Vec::new();
                for value in values {
                    let option = options
                        .iter()
                        .enumerate()
                        .find(|(at, _)| at.to_string() == value);
                    let label = option.ok_or(Refused::Invalid)?.1;
                    if labels.contains(label) {
                        return Err(Refused::Invalid);
                    }
                    labels.push(label.clone());
                }
                labels
            }
            (Answer::Write, Reply::Written(text))
                if !text.trim().is_empty() && text.encode_utf16().count() <= WRITTEN_UNITS =>
            {
                if !self.card.fits_hook(&text) {
                    return Err(Refused::TooLong);
                }
                vec![text]
            }
            (Answer::Select(_) | Answer::Write, _) => return Err(Refused::Invalid),
            (_, Reply::Button) => Vec::new(),
            _ => return Err(Refused::Invalid),
        };
        Ok(self
            .change(pool, |card| card.select(index, user, selected, app))
            .await?)
    }
}

pub(crate) async fn app_answer(
    pool: &PgPool,
    access: Access,
    owner: u64,
    press: Press<'_>,
) -> Result<bool, Refused> {
    let (nonce, _) = press.card.rsplit_once('-').ok_or(Refused::Unknown)?;
    let row = Row::load(pool, nonce).await?;
    let mut row = row
        .filter(|row| row.card.token() == press.card)
        .ok_or(Refused::Ended)?;
    let ask = Ask {
        channel: ChannelId::new(press.channel),
        user: owner,
        revision: u64::try_from(press.revision).map_err(|_| Refused::Changed)?,
        part: press.component,
    };
    let index = row
        .admit(&access, ask)
        .await
        .map_err(|refused| match refused {
            Refused::Unavailable(error) if error.is::<NotAllowed>() => Refused::Unknown,
            refused => refused,
        })?;
    let reply = match press.input {
        Input::Button => Reply::Button,
        Input::Choice { values } => Reply::Picked(values),
        Input::Form { mut values } => match values.remove(FIELD) {
            Some(Value::String(text)) if values.is_empty() => Reply::Written(text),
            _ => return Err(Refused::Invalid),
        },
    };
    row.take(pool, (index, owner), reply, Some(press.request))
        .await
}
