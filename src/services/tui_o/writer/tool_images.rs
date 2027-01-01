use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::domain::tool_summary::code_mode::{ShownUploads, shown_uploads};
use crate::runtime_layout::PRIVATE_IMAGES;
use crate::services::image_format::{self, Rejected};
use crate::services::tui_o::shadow::ShadowProvider;

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum OmitReason {
        TooLarge => "too_large",
        UnsupportedType => "unsupported_type",
        ExternalRef => "external_ref",
    }
    pub(crate) fn as_str(self) -> &'static str
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageBody {
    Inline {
        media_type: String,
        sha256: String,
        bytes: Vec<u8>,
    },
    Omitted(OmitReason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolImage {
    pub(crate) call_id: String,
    pub body: ImageBody,
}

pub(crate) fn extract(provider: ShadowProvider, record: &Value) -> Vec<ToolImage> {
    let payload = &record["payload"];
    match (provider, str_at(record, "type")) {
        (ShadowProvider::Claude, Some("user")) => claude_parts(record, "tool_result")
            .flat_map(|item| {
                let call_id = str_at(item, "tool_use_id");
                images_of(call_id, item.get("content"), "image", claude_image)
            })
            .collect(),
        (ShadowProvider::Codex, Some("response_item"))
            if matches!(
                str_at(payload, "type"),
                Some("function_call_output" | "custom_tool_call_output")
            ) =>
        {
            let call_id = str_at(payload, "call_id");
            images_of(call_id, payload.get("output"), "input_image", codex_image)
        }
        _ => Vec::new(),
    }
}

pub(crate) fn recorded(result: &Value) -> Vec<ToolImage> {
    images_of(
        str_at(result, "call_id"),
        result.get("content"),
        "image",
        |part| inline(str_at(part, "media_type"), str_at(part, "data")),
    )
}

pub(crate) const DEFAULT_IMAGE_LABEL: &str = "도구 이미지";

pub fn image_label(mime: &str, hash: &str, text: Option<&str>) -> Option<(String, String)> {
    let ext = mime.strip_prefix("image/")?;
    let filename = format!("{}.{ext}", &hash[..12]);
    let payload = format!("-# 🖼️ {}", text.unwrap_or(DEFAULT_IMAGE_LABEL));
    Some((filename, payload))
}

pub(crate) fn opened_uploads(
    provider: ShadowProvider,
    record: &Value,
    is_upload: impl Fn(&str) -> bool,
    is_private: impl Fn(&str) -> bool,
) -> Vec<(&str, ShownUploads)> {
    let opened = |input: &Value, field| {
        let path = str_at(input, field)?;
        if is_private(path) {
            Some(ShownUploads::Private)
        } else {
            is_upload(path).then_some(ShownUploads::All)
        }
    };
    match provider {
        ShadowProvider::Claude => claude_parts(record, "tool_use")
            .filter(|item| str_at(item, "name") == Some("Read"))
            .filter_map(|call| {
                Some((
                    str_at(call, "id")?,
                    opened(call.get("input")?, "file_path")?,
                ))
            })
            .collect(),
        ShadowProvider::Codex => {
            let call = record.get("payload").unwrap_or(&Value::Null);
            let uploads = match (str_at(call, "type"), str_at(call, "name")) {
                (Some("function_call"), Some("view_image")) => str_at(call, "arguments")
                    .and_then(|input| opened(&serde_json::from_str(input).ok()?, "path")),
                (Some("custom_tool_call"), Some("exec")) => {
                    str_at(call, "input").and_then(|source| {
                        shown_uploads(source, &is_upload, &is_private, PRIVATE_IMAGES)
                    })
                }
                _ => None,
            };
            str_at(call, "call_id").zip(uploads).into_iter().collect()
        }
    }
}

pub(crate) fn waited_cell(record: &Value) -> Option<(&str, String)> {
    let call = record.get("payload")?;
    if str_at(call, "type") != Some("function_call") || str_at(call, "name") != Some("wait") {
        return None;
    }
    let input: Value = serde_json::from_str(str_at(call, "arguments")?).ok()?;
    Some((str_at(call, "call_id")?, str_at(&input, "cell_id")?.into()))
}

pub(crate) fn running_cell(record: &Value) -> Option<&str> {
    let output = record.pointer("/payload/output")?;
    let text = output
        .as_str()
        .or_else(|| output.pointer("/0/text")?.as_str())?;
    text.lines()
        .next()?
        .strip_prefix("Script running with cell ID ")
        .map(str::trim)
}

fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn claude_parts<'a>(record: &'a Value, kind: &str) -> impl Iterator<Item = &'a Value> {
    record
        .pointer("/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(move |item| str_at(item, "type") == Some(kind))
}

fn images_of(
    call_id: Option<&str>,
    parts: Option<&Value>,
    image_type: &str,
    body: fn(&Value) -> ImageBody,
) -> Vec<ToolImage> {
    let Some(call_id) = call_id.filter(|id| !id.is_empty()) else {
        return Vec::new();
    };
    parts
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|part| str_at(part, "type") == Some(image_type))
        .map(|part| ToolImage {
            call_id: call_id.to_owned(),
            body: body(part),
        })
        .collect()
}

fn claude_image(part: &Value) -> ImageBody {
    let source = part.get("source").unwrap_or(&Value::Null);
    match str_at(source, "type") {
        Some("base64") => inline(str_at(source, "media_type"), str_at(source, "data")),
        Some("url" | "file") => ImageBody::Omitted(OmitReason::ExternalRef),
        _ => ImageBody::Omitted(OmitReason::UnsupportedType),
    }
}

fn codex_image(part: &Value) -> ImageBody {
    let Some(url) = str_at(part, "image_url") else {
        return ImageBody::Omitted(match part.get("file_id") {
            Some(_) => OmitReason::ExternalRef,
            None => OmitReason::UnsupportedType,
        });
    };
    match url
        .strip_prefix("data:")
        .map(|url| url.split_once(";base64,"))
    {
        Some(Some((media_type, data))) => inline(Some(media_type), Some(data)),
        Some(None) => ImageBody::Omitted(OmitReason::UnsupportedType),
        None => ImageBody::Omitted(OmitReason::ExternalRef),
    }
}

fn inline(media_type: Option<&str>, data: Option<&str>) -> ImageBody {
    let omitted = ImageBody::Omitted;
    let (Some(media_type), Some(data)) = (media_type, data) else {
        return omitted(OmitReason::UnsupportedType);
    };
    if !image_format::encoded_fits(data.len()) {
        return omitted(OmitReason::TooLarge);
    }
    let Ok(bytes) = STANDARD.decode(data) else {
        return omitted(OmitReason::UnsupportedType);
    };
    let media_type = media_type.to_ascii_lowercase();
    match image_format::check_bytes(&media_type, &bytes) {
        Ok(()) => ImageBody::Inline {
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            media_type,
            bytes,
        },
        Err(Rejected::Size) if !bytes.is_empty() => omitted(OmitReason::TooLarge),
        Err(_) => omitted(OmitReason::UnsupportedType),
    }
}
