use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use poise::serenity_prelude::{
    CreateActionRow, CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption,
};
use serde_json::Value;

use super::{REPOST_NOTE, RepostIds};

const PREFIX: &str = "adk:repost:";
const WIDTH: usize = 100;
const PER_ROW: usize = 25;

fn id(nonce: &str, row: usize, total: usize) -> String {
    format!("{PREFIX}v1:{nonce}:{row}/{total}")
}

pub(super) fn rows(ids: &RepostIds) -> Vec<CreateActionRow> {
    let encoded = URL_SAFE_NO_PAD.encode(ids.marker());
    let count = encoded.len().div_ceil(WIDTH);
    let total = count.div_ceil(PER_ROW);
    (0..total)
        .map(|row| {
            let options = (row * PER_ROW..count.min((row + 1) * PER_ROW))
                .map(|i| {
                    CreateSelectMenuOption::new(
                        &encoded[i * WIDTH..encoded.len().min((i + 1) * WIDTH)],
                        i.to_string(),
                    )
                })
                .collect();
            let menu = CreateSelectMenu::new(
                id(ids.nonce(), row, total),
                CreateSelectMenuKind::String { options },
            )
            .placeholder(REPOST_NOTE)
            .disabled(true);
            CreateActionRow::SelectMenu(menu)
        })
        .collect()
}

pub fn observed(components: &Value, received_nonce: Option<&str>) -> Option<String> {
    let rows = components.as_array()?;
    if !rows
        .iter()
        .flat_map(|row| row["components"].as_array().into_iter().flatten())
        .any(|menu| {
            menu["custom_id"]
                .as_str()
                .is_some_and(|s| s.starts_with(PREFIX))
                || menu["placeholder"] == REPOST_NOTE
        })
    {
        return None;
    }
    Some(match decode(rows, received_nonce) {
        Some(marker) => format!("{REPOST_NOTE} {marker}"),
        None => REPOST_NOTE.to_owned(),
    })
}

fn decode(rows: &[Value], received_nonce: Option<&str>) -> Option<String> {
    if rows.len() > 5 {
        return None;
    }
    let nonce = rows.first()?["components"][0]["custom_id"]
        .as_str()?
        .strip_prefix(PREFIX)?
        .strip_prefix("v1:")?
        .split(':')
        .next()?;
    if received_nonce.is_some_and(|received| received != nonce) {
        return None;
    }
    let mut encoded = String::new();
    for (r, row) in rows.iter().enumerate() {
        let [menu] = row["components"].as_array()?.as_slice() else {
            return None;
        };
        if row["type"] != 1
            || menu["type"] != 3
            || menu["disabled"] != true
            || menu["placeholder"] != REPOST_NOTE
            || menu["custom_id"] != id(nonce, r, rows.len())
        {
            return None;
        }
        let options = menu["options"].as_array()?;
        if !(1..=PER_ROW).contains(&options.len())
            || (r + 1 < rows.len() && options.len() != PER_ROW)
        {
            return None;
        }
        for (i, option) in options.iter().enumerate() {
            let label = option["label"].as_str()?;
            let last = r + 1 == rows.len() && i + 1 == options.len();
            if option["value"] != (r * PER_ROW + i).to_string()
                || label.is_empty()
                || label.len() > WIDTH
                || (!last && label.len() != WIDTH)
            {
                return None;
            }
            encoded.push_str(label);
        }
    }
    let marker = String::from_utf8(URL_SAFE_NO_PAD.decode(encoded).ok()?).ok()?;
    (RepostIds::for_piece(&marker)?.nonce() == nonce).then_some(marker)
}
