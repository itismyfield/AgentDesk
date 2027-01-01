use std::io::{Cursor, Read};
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

use crate::db::decisions::requests::Image;
use crate::domain::decision_options::OptionRow;

pub const RULE: &str = "images: up to 4 static PNG/JPEG files, max 2 MiB each and 16 megapixels, file required (CLI local path, API Base64), optional caption (1–1024 UTF-16 units), place context or option:<key> or omit for end";
pub const COUNT: usize = 4;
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

pub async fn displayed(
    pool: &sqlx::PgPool,
    registry: Option<&crate::services::chat::status::HealthRegistry>,
    request: &crate::db::decisions::requests::RequestRow,
    index: usize,
) -> Option<(&'static str, Vec<u8>)> {
    let image = request.images.get(index).filter(|_| index < COUNT)?;
    let bytes = if let Some(bytes) = request
        .uploads
        .get(index)
        .filter(|bytes| !bytes.is_empty() && bytes.len() <= LIMIT)
    {
        bytes.clone()
    } else {
        if request.post_deleted {
            return None;
        }
        let (channel, message) = if request.scope == "dm" {
            (&request.dm_channel_id, &request.dm_message_id)
        } else {
            (
                &request.publication.forum_thread_id,
                &request.publication.forum_message_id,
            )
        };
        let channel = channel.as_deref()?;
        let message = message.as_deref()?;
        let (logical, provider) = super::runtime::binding(pool, request).await.ok()?;
        let shared = registry?.bound(logical, &provider).await.ok()?;
        let ctx = crate::services::chat::outbound::bot_http::context(&shared.http)?;
        let value = crate::services::chat::http::channel_message_value(
            &ctx.http,
            channel.parse().ok()?,
            message.parse().ok()?,
        )
        .await
        .ok()?;
        if value["id"].as_str() != Some(message) || value["channel_id"].as_str() != Some(channel) {
            return None;
        }
        let attachment = value["attachments"]
            .as_array()?
            .iter()
            .find(|a| a["filename"].as_str() == Some(image.filename.as_str()))?;
        if attachment["size"].as_u64()? > LIMIT as u64
            || !matches!(
                attachment["content_type"].as_str()?,
                "image/png" | "image/jpeg"
            )
        {
            return None;
        }
        let url = attachment["url"].as_str()?;
        let path = url::Url::parse(url).ok()?;
        let attachment_id = attachment["id"].as_str()?;
        let _: u64 = attachment_id.parse().ok()?;
        if path.path() != format!("/attachments/{channel}/{attachment_id}/{}", image.filename) {
            return None;
        }
        crate::services::chat::input::start::attachments::download_bounded(url, LIMIT)
            .await
            .ok()?
    };
    let filename = image.filename.clone();
    tokio::task::spawn_blocking(move || {
        if bytes.len() > LIMIT {
            return None;
        }
        let ext = image_format(&bytes)?;
        if filename != format!("decision-{index}.{ext}") {
            return None;
        }
        Some((
            if ext == "png" {
                "image/png"
            } else {
                "image/jpeg"
            },
            bytes,
        ))
    })
    .await
    .ok()?
}
