const ASKED_LIMIT: usize = 1_400;

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct AskOption {
    pub label: String,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub recommendation_percent: Option<i16>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "dashboard-ts", ts(type = "true"))]
    pub recommended: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "dashboard-ts", ts(type = "true"))]
    pub ends_item: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Recipient {
    User(String),
    Direct { dm_only: String },
}

impl Recipient {
    pub fn specified(&self) -> Option<&Self> {
        (!matches!(self, Self::User(id) if id.trim().is_empty())).then_some(self)
    }

    pub fn value(&self) -> &str {
        match self {
            Self::User(id) | Self::Direct { dm_only: id } => id.trim(),
        }
    }

    pub fn resolve(&self, owner: Option<u64>, allowed: &[u64]) -> Result<Self, &'static str> {
        let direct = matches!(self, Self::Direct { .. });
        let id = self.value();
        let owner_alias = direct && id == "owner";
        let owner = owner.filter(|id| *id != 0).ok_or(if owner_alias {
            "decision_bot_unavailable"
        } else {
            "recipient_not_allowed"
        })?;
        let id = if owner_alias {
            owner.to_string()
        } else {
            registered_recipient(owner, allowed, id).ok_or("recipient_not_allowed")?;
            id.to_owned()
        };
        Ok(if direct {
            Self::Direct { dm_only: id }
        } else {
            Self::User(id)
        })
    }
}

pub fn registered_recipient(owner: u64, allowed: &[u64], id: &str) -> Option<u64> {
    id.parse()
        .ok()
        .filter(|id| *id != 0 && (*id == owner || allowed.contains(id)))
}

pub type OptionRow = AskOption;

fn reads_as_ordinal(name: &str) -> bool {
    let digits = name.strip_suffix('번').unwrap_or(name);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

pub fn stored_options(asked: &[AskOption], multiple: bool) -> Result<Vec<OptionRow>, &'static str> {
    match (multiple, asked.len()) {
        (false, 2..=5) | (true, 1..=25) => {}
        (false, _) => return Err("options_must_be_two_to_five"),
        (true, _) => return Err("options_must_be_one_to_twenty_five"),
    }
    let mut names: Vec<&str> = Vec::new();
    let mut options = Vec::new();
    for option in asked {
        let key = option.key.as_deref().map(str::trim);
        for name in std::iter::once(option.label.trim()).chain(key) {
            if name.is_empty() || reads_as_ordinal(name) || names.contains(&name) {
                return Err("option_names_must_be_distinct_words");
            }
            names.push(name);
        }
        options.push(OptionRow {
            label: option.label.trim().to_string(),
            key: key.map(str::to_string),
            recommended: multiple && option.recommended,
            ..option.clone()
        });
    }
    let percents: Vec<i16> = (options.iter())
        .filter_map(|option| option.recommendation_percent)
        .collect();
    let whole = !multiple
        && percents.len() == options.len()
        && percents.iter().all(|percent| (0..=100).contains(percent))
        && percents.iter().sum::<i16>() == 100;
    if !percents.is_empty() && !whole {
        return Err("recommendation_must_cover_every_option_and_sum_to_100");
    }
    Ok(options)
}

pub fn fits(texts: [&str; 4], asked: &[AskOption]) -> bool {
    let options = asked.iter().flat_map(|o| [o.label.as_str(), &o.detail]);
    let units = |text: &str| text.encode_utf16().count();
    options.chain(texts).map(units).sum::<usize>() <= ASKED_LIMIT
}
