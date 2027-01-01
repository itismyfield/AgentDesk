use std::io::{Cursor, Read};
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

use crate::db::decisions::requests::Image;
use crate::domain::decision_options::OptionRow;

pub const RULE: &str = "images: up to 4 static PNG/JPEG files, max 2 MiB each and 16 megapixels, file required (CLI local path, API Base64), optional caption (1–1024 UTF-16 units), place context or option:<key> or omit for end";
pub(super) const COUNT: usize = 4;
pub(super) const LIMIT: usize = 2 << 20;
const PIXELS: u64 = 16_000_000;

pub fn empty() -> Value {
    Value::Array(Vec::new())
}

pub fn upload(body: &mut Value, root: &Path) -> Result<(), String> {
    let Some(images) = body.get_mut("images") else {
        return Ok(());
    };
    let invalid = || format!("decision ask: 422 {RULE}");
    let images = images
        .as_array_mut()
        .filter(|v| v.len() <= COUNT)
        .ok_or_else(invalid)?;
    for image in images {
        let file = image["file"].as_str().ok_or_else(invalid)?;
        let path = root.join(file);
        if !path.is_file() {
            return Err(format!("{} (missing file: {file})", invalid()));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|f| f.take(LIMIT as u64 + 1).read_to_end(&mut bytes))
            .map_err(|e| format!("{} ({file}: {e})", invalid()))?;
        if bytes.is_empty() || bytes.len() > LIMIT {
            return Err(invalid());
        }
        image["file"] = STANDARD.encode(bytes).into();
    }
    Ok(())
}

pub fn image_format(bytes: &[u8]) -> Option<&'static str> {
    preview_format(bytes).ok()
}

pub(super) fn preview_format(bytes: &[u8]) -> Result<&'static str, &'static str> {
    const INVALID: &str = "그림이 아님";
    if bytes.starts_with(b"\xff\xd8") {
        let mut decoder = jpeg_decoder::Decoder::new(bytes);
        decoder.set_max_decoding_buffer_size(64_000_000);
        decoder.read_info().map_err(|_| INVALID)?;
        let info = decoder.info().ok_or(INVALID)?;
        if u64::from(info.width) * u64::from(info.height) > PIXELS {
            return Err("너무 큼");
        }
        decoder.decode().map_err(|_| INVALID)?;
        return Ok("jpg");
    }
    let mut reader = png::Decoder::new(Cursor::new(bytes))
        .read_info()
        .map_err(|_| INVALID)?;
    let info = reader.info();
    if u64::from(info.width) * u64::from(info.height) > PIXELS {
        return Err("너무 큼");
    }
    if info.animation_control.is_some() {
        return Err(INVALID);
    }
    while reader.next_row().map_err(|_| INVALID)?.is_some() {}
    reader.finish().map_err(|_| INVALID)?;
    Ok("png")
}

pub(super) fn missing_line(missing: &[(String, &'static str)]) -> String {
    if missing.is_empty() {
        return String::new();
    }
    let mut grouped = Vec::<(&str, Vec<&str>)>::new();
    for (name, reason) in missing {
        if let Some((_, reasons)) = grouped.iter_mut().find(|(n, _)| *n == name.as_str()) {
            if !reasons.contains(reason) {
                reasons.push(reason);
            }
        } else {
            grouped.push((name.as_str(), vec![reason]));
        }
    }
    let groups: Vec<_> = grouped.into_iter().map(|(n, r)| (n, r.join("/"))).collect();
    let mut line = String::from("빠진 사진: ");
    let used = groups
        .iter()
        .map(|(_, reason)| reason.encode_utf16().count() + 4)
        .sum::<usize>();
    let room = 200usize.saturating_sub(line.encode_utf16().count() + used) / groups.len();
    for (index, (name, reason)) in groups.iter().enumerate() {
        if index > 0 {
            line.push_str(", ");
        }
        let short = name.encode_utf16().count() > room;
        let mut left = room.saturating_sub(usize::from(short));
        for c in name.chars() {
            let Some(rest) = left.checked_sub(c.len_utf16()) else {
                break;
            };
            left = rest;
            line.push(if c.is_whitespace() || c.is_control() {
                ' '
            } else {
                c
            });
        }
        if short {
            line.push('…');
        }
        line.push('(');
        line.push_str(reason);
        line.push(')');
    }
    line
}

#[derive(serde::Deserialize)]
struct Upload {
    file: String,
    caption: Option<String>,
    place: Option<String>,
}

pub async fn validate(value: &Value, options: &[OptionRow]) -> Option<(Vec<Image>, Vec<Vec<u8>>)> {
    let items = value.as_array().filter(|v| v.len() <= COUNT)?;
    let mut images = Vec::new();
    let mut uploads = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Upload {
            file,
            caption,
            place,
        } = serde_json::from_value(item.clone()).ok()?;
        if let Some(place) = &place
            && place != "context"
            && !place
                .strip_prefix("option:")
                .is_some_and(|key| options.iter().any(|o| o.key.as_deref() == Some(key)))
        {
            return None;
        }
        if caption.as_ref().is_some_and(|s| {
            s.trim().is_empty() || s.contains('\0') || s.encode_utf16().count() > 1024
        }) {
            return None;
        }
        let bytes = STANDARD.decode(file).ok()?;
        if bytes.len() > LIMIT {
            return None;
        }
        let (bytes, extension) = tokio::task::spawn_blocking(move || {
            let extension = image_format(&bytes)?;
            Some((bytes, extension))
        })
        .await
        .ok()??;
        images.push(Image {
            filename: format!("decision-{index}.{extension}"),
            caption,
            place,
        });
        uploads.push(bytes);
    }
    Some((images, uploads))
}
