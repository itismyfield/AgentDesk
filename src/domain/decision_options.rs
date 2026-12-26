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
    remaining(texts, asked).is_some()
}

pub fn remaining(texts: [&str; 4], asked: &[AskOption]) -> Option<usize> {
    let options = asked.iter().flat_map(|o| [o.label.as_str(), &o.detail]);
    let units = |text: &str| text.encode_utf16().count();
    ASKED_LIMIT.checked_sub(options.chain(texts).map(units).sum())
}

pub fn shorten(
    asked: &str,
    every: usize,
    text: impl Fn(&str, bool, usize) -> String,
    fits: impl Fn(&str) -> bool,
) -> Option<String> {
    let whole = fits(&text(asked, true, every)) || fits(&text(asked, true, 0));
    let mut kept = (0..=every).rev().map(|kept| text(asked, whole, kept));
    kept.find(|text| fits(text)).or_else(|| {
        let cuts = asked.char_indices().rev();
        let mut cut = cuts.map(|(end, _)| text(&asked[..end], whole, 0));
        cut.find(|text| fits(text))
    })
}
