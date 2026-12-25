//! Images inside tool results, read from raw transcript rows; nothing here records or posts.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::domain::tool_summary::code_mode::{ShownUploads, shown_uploads};
use crate::services::discord::outbound::image_format::{self, Rejected};
use crate::services::tui_o::shadow::ShadowProvider;

/// A settled native turn: its opener id, or `edge:{source}:{start}` when capture began mid-turn.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NativeTurn(String);

impl NativeTurn {
    pub(crate) fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

enum_labels!(
    /// Why an image is not attached; `NotConfirmed` comes from settlement, never from extraction.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum OmitReason {
        TooLarge => "too_large",
        UnsupportedType => "unsupported_type",
        /// A file id or URL whose bytes are not in the transcript.
        ExternalRef => "external_ref",
        NotConfirmed => "not_confirmed",
    }
    pub(crate) fn as_str(self) -> &'static str
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImageBody {
    /// Decoded bytes that passed the shared MIME, size and magic checks; `sha256` is lowercase hex.
    Inline {
        media_type: String,
        sha256: String,
        bytes: Vec<u8>,
    },
    Omitted(OmitReason),
}

/// One image block of a tool result; `index` counts image blocks within that result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolImage {
    pub(crate) call_id: String,
    pub(crate) index: usize,
    pub(crate) body: ImageBody,
}

/// Every image of the tool results in one raw `record`; a row without one yields nothing.
pub(crate) fn extract(provider: ShadowProvider, record: &Value) -> Vec<ToolImage> {
    let results = match provider {
        ShadowProvider::Claude => claude_results(record),
        ShadowProvider::Codex => codex_result(record).into_iter().collect(),
    };
    numbered(results)
}

pub(crate) fn recorded(result: &Value) -> Vec<ToolImage> {
    numbered(images_of(
        str_at(result, "call_id"),
        result.get("content"),
        "image",
        |part| inline(str_at(part, "media_type"), str_at(part, "data")),
    ))
}

pub(super) fn image_label(media_type: &str, sha256: &str) -> Option<(String, String)> {
    let ext = media_type.strip_prefix("image/")?;
    let filename = format!("{}.{ext}", &sha256[..12]);
    let payload = format!("-# 🖼️ {filename}");
    Some((filename, payload))
}

fn numbered<'a>(results: impl IntoIterator<Item = (&'a str, Vec<ImageBody>)>) -> Vec<ToolImage> {
    let images = results.into_iter().flat_map(|(call_id, bodies)| {
        bodies
            .into_iter()
            .enumerate()
            .map(move |(index, body)| ToolImage {
                call_id: call_id.to_owned(),
                index,
                body,
            })
    });
    images.collect()
}

pub(crate) fn opened_uploads(
    provider: ShadowProvider,
    record: &Value,
    is_upload: impl Fn(&str) -> bool,
) -> Vec<(&str, ShownUploads)> {
    let opened = |input: &Value, field| {
        str_at(input, field)
            .is_some_and(&is_upload)
            .then_some(ShownUploads::All)
    };
    match provider {
        ShadowProvider::Claude => {
            let items = record.pointer("/message/content").and_then(Value::as_array);
            let calls = items.into_iter().flatten().filter(|item| {
                str_at(item, "type") == Some("tool_use") && str_at(item, "name") == Some("Read")
            });
            calls
                .filter_map(|call| {
                    Some((
                        str_at(call, "id")?,
                        opened(call.get("input")?, "file_path")?,
                    ))
                })
                .collect()
        }
        ShadowProvider::Codex => {
            let call = record.get("payload").unwrap_or(&Value::Null);
            let uploads = match (str_at(call, "type"), str_at(call, "name")) {
                (Some("function_call"), Some("view_image")) => str_at(call, "arguments")
                    .and_then(|input| opened(&serde_json::from_str(input).ok()?, "path")),
                (Some("custom_tool_call"), Some("exec")) => {
                    str_at(call, "input").and_then(|source| shown_uploads(source, &is_upload))
                }
                _ => None,
            };
            str_at(call, "call_id").zip(uploads).into_iter().collect()
        }
    }
}

fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `(call id, image bodies)` of one tool result, or `None` when its content holds no image block.
fn images_of<'a>(
    call_id: Option<&'a str>,
    parts: Option<&'a Value>,
    image_type: &str,
    body: fn(&Value) -> ImageBody,
) -> Option<(&'a str, Vec<ImageBody>)> {
    let call_id = call_id.filter(|id| !id.is_empty())?;
    let parts = parts?.as_array()?.iter();
    let bodies: Vec<ImageBody> = parts
        .filter(|part| str_at(part, "type") == Some(image_type))
        .map(body)
        .collect();
    (!bodies.is_empty()).then_some((call_id, bodies))
}

fn claude_results(record: &Value) -> Vec<(&str, Vec<ImageBody>)> {
    if str_at(record, "type") != Some("user") {
        return Vec::new();
    }
    let items = record.pointer("/message/content").and_then(Value::as_array);
    let results = items.into_iter().flatten();
    let results = results.filter(|item| str_at(item, "type") == Some("tool_result"));
    let images = results.filter_map(|item| {
        let call_id = str_at(item, "tool_use_id");
        images_of(call_id, item.get("content"), "image", claude_image)
    });
    images.collect()
}

fn claude_image(part: &Value) -> ImageBody {
    let source = part.get("source").unwrap_or(&Value::Null);
    match str_at(source, "type") {
        Some("base64") => inline(str_at(source, "media_type"), str_at(source, "data")),
        Some("url" | "file") => ImageBody::Omitted(OmitReason::ExternalRef),
        _ => ImageBody::Omitted(OmitReason::UnsupportedType),
    }
}

fn codex_result(record: &Value) -> Option<(&str, Vec<ImageBody>)> {
    let payload = record.get("payload")?;
    let output = matches!(
        (str_at(record, "type"), str_at(payload, "type")),
        (
            Some("response_item"),
            Some("function_call_output" | "custom_tool_call_output")
        )
    );
    let call_id = output.then(|| str_at(payload, "call_id")).flatten();
    images_of(call_id, payload.get("output"), "input_image", codex_image)
}

/// Only an inline `data:<mime>;base64,` URL carries bytes; any other URL or a file id is a reference.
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
