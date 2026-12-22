const MAX_OPTIONS: usize = 5;
const ASKED_LIMIT: usize = 1_400;

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct AskOption {
    pub label: String,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub recommendation_percent: Option<i16>,
}

fn reads_as_ordinal(name: &str) -> bool {
    let digits = name.strip_suffix('번').unwrap_or(name);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

pub fn stored_options(asked: &[AskOption]) -> Result<Vec<OptionRow>, &'static str> {
    if !(2..=MAX_OPTIONS).contains(&asked.len()) {
        return Err("options_must_be_two_to_five");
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
            detail: option.detail.clone(),
            recommendation_percent: option.recommendation_percent,
        });
    }
    let percents: Vec<i16> = (options.iter())
        .filter_map(|option| option.recommendation_percent)
        .collect();
    let whole = percents.len() == options.len()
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

/// One option of a request, in the order it was asked.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct OptionRow {
    pub label: String,
    pub key: Option<String>,
    pub detail: String,
    pub recommendation_percent: Option<i16>,
}
