use std::io::{Cursor, Read};
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

use super::{AskError, OptionRow};
use crate::db::decisions::requests::Image;

pub(crate) const RULE: &str = "images: up to 4 static PNG/JPEG files, max 2 MiB each and 16 megapixels, file required (CLI local path, API Base64), optional caption (1–1024 UTF-16 units), place context or option:<key> or omit for end";
const LIMIT: usize = 2 << 20;
const PIXELS: u64 = 16_000_000;

pub(super) fn empty() -> Value {
    Value::Array(Vec::new())
}

pub(crate) fn upload(body: &mut Value, root: &Path) -> Result<(), String> {
    let Some(images) = body.get_mut("images") else {
        return Ok(());
    };
    let invalid = || format!("decision ask: 422 {RULE}");
    let images = images
        .as_array_mut()
        .filter(|v| v.len() <= 4)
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

fn image_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\xff\xd8") {
        let mut decoder = jpeg_decoder::Decoder::new(bytes);
        decoder.set_max_decoding_buffer_size(64_000_000);
        decoder.read_info().ok()?;
        let info = decoder.info()?;
        if u64::from(info.width) * u64::from(info.height) > PIXELS {
            return None;
        }
        decoder.decode().ok()?;
        return Some("jpg");
    }
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().ok()?;
    let info = reader.info();
    if u64::from(info.width) * u64::from(info.height) > PIXELS || info.animation_control.is_some() {
        return None;
    }
    while reader.next_row().ok()?.is_some() {}
    reader.finish().ok()?;
    Some("png")
}

#[derive(serde::Deserialize)]
struct Upload {
    file: String,
    caption: Option<String>,
    place: Option<String>,
}

pub(super) async fn validate(
    value: &Value,
    options: &[OptionRow],
) -> Result<(Vec<Image>, Vec<Vec<u8>>), AskError> {
    let invalid = || AskError::Invalid(RULE);
    let items = value
        .as_array()
        .filter(|v| v.len() <= 4)
        .ok_or_else(invalid)?;
    let mut images = Vec::new();
    let mut uploads = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Upload {
            file,
            caption,
            place,
        } = serde_json::from_value(item.clone()).map_err(|_| invalid())?;
        if let Some(place) = &place
            && place != "context"
            && !place
                .strip_prefix("option:")
                .is_some_and(|key| options.iter().any(|o| o.key.as_deref() == Some(key)))
        {
            return Err(invalid());
        }
        if caption.as_ref().is_some_and(|s| {
            s.trim().is_empty() || s.contains('\0') || s.encode_utf16().count() > 1024
        }) {
            return Err(invalid());
        }
        let bytes = STANDARD.decode(file).map_err(|_| invalid())?;
        if bytes.len() > LIMIT {
            return Err(invalid());
        }
        let (bytes, extension) = tokio::task::spawn_blocking(move || {
            let extension = image_format(&bytes)?;
            Some((bytes, extension))
        })
        .await
        .map_err(|_| invalid())?
        .ok_or_else(invalid)?;
        images.push(Image {
            filename: format!("decision-{index}.{extension}"),
            caption,
            place,
        });
        uploads.push(bytes);
    }
    Ok((images, uploads))
}
