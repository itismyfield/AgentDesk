//! Shared terminal metadata for Discord completion footers.

use crate::services::terminal_status_formatting::format_subtext_lines;

const ELAPSED_PREFIX: &str = "⏱ ";
const RATE_LIMIT_PREFIX: &str = "⏳ ";
const HOST_PREFIX: &str = "🖥️ ";
const METADATA_SUFFIX_SEPARATOR: &str = "\u{2063}";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::services::discord) struct CompletionFooterMetadata {
    elapsed: Option<String>,
    context: Option<String>,
    rate_limit: Option<String>,
    host: Option<String>,
}

pub(in crate::services::discord) fn completion_footer_metadata_from_block(
    block: Option<&str>,
) -> CompletionFooterMetadata {
    block
        .map(split_metadata_suffix)
        .map(|(_, metadata)| metadata)
        .unwrap_or_default()
}

impl CompletionFooterMetadata {
    pub(in crate::services::discord) fn subtext_lines(&self) -> Vec<String> {
        let lines = self.lines();
        format_subtext_lines(lines.iter().map(String::as_str))
    }

    fn lines(&self) -> Vec<String> {
        [
            self.elapsed
                .as_deref()
                .map(|value| format!("{ELAPSED_PREFIX}{value}")),
            self.context.clone(),
            self.rate_limit
                .as_deref()
                .map(|value| format!("{RATE_LIMIT_PREFIX}{value}")),
            self.host
                .as_deref()
                .map(|value| format!("{HOST_PREFIX}{value}")),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

fn is_context_line(line: &str) -> bool {
    matches!(line.trim().chars().next(), Some('📦' | '⚠')) && line.contains("auto-compact")
}

fn split_metadata_suffix(block: &str) -> (&str, CompletionFooterMetadata) {
    let separator = format!("\n{METADATA_SUFFIX_SEPARATOR}\n");
    let Some((content, suffix)) = block.split_once(&separator) else {
        return (block, CompletionFooterMetadata::default());
    };
    let mut metadata = CompletionFooterMetadata::default();
    for segment in suffix.split(&separator) {
        for line in segment.lines().map(str::trim) {
            if let Some(value) = line.strip_prefix(ELAPSED_PREFIX) {
                metadata
                    .elapsed
                    .get_or_insert_with(|| value.trim().to_string());
            } else if is_context_line(line) {
                metadata.context.get_or_insert_with(|| line.to_string());
            } else if let Some(value) = line.strip_prefix(RATE_LIMIT_PREFIX) {
                metadata
                    .rate_limit
                    .get_or_insert_with(|| value.trim().to_string());
            } else if let Some(value) = line.strip_prefix(HOST_PREFIX) {
                metadata
                    .host
                    .get_or_insert_with(|| value.trim().to_string());
            } else {
                return (block, CompletionFooterMetadata::default());
            }
        }
    }
    if metadata.lines().is_empty() {
        (block, CompletionFooterMetadata::default())
    } else {
        (content, metadata)
    }
}

#[cfg(test)]
pub(in crate::services::discord) mod tests {
    use super::*;

    #[test]
    fn visible_completed_footer_never_becomes_internal_metadata_4860() {
        let visible = "-# ⏱ 1m32s · fable-5 · 🖥️ mac-book · 📦 261k (26%)";
        assert_eq!(
            completion_footer_metadata_from_block(Some(visible)),
            CompletionFooterMetadata::default()
        );
    }

    #[test]
    fn metadata_roundtrip_preserves_all_available_lines_4806() {
        let stored = format!(
            "Context\n\n{METADATA_SUFFIX_SEPARATOR}\n⏱ 2m 34s\n⏳ 5h 80% · 7d 60%\n🖥️ node-a"
        );
        let recovered = completion_footer_metadata_from_block(Some(&stored));

        assert_eq!(
            recovered.lines(),
            ["⏱ 2m 34s", "⏳ 5h 80% · 7d 60%", "🖥️ node-a"]
        );
    }

    #[test]
    fn quoted_prefix_lines_never_suppress_or_recover_metadata_4806() {
        let quoted = "Tasks\n⏱ quoted duration\n⏳ quoted quota\n🖥️ quoted host";
        assert_eq!(
            completion_footer_metadata_from_block(Some(quoted)),
            CompletionFooterMetadata::default()
        );
    }

    #[test]
    fn duplicate_separators_never_leave_old_metadata_in_content_4806() {
        let duplicated = format!(
            "Context\n\n{METADATA_SUFFIX_SEPARATOR}\n⏱ 2m 34s\n\n{METADATA_SUFFIX_SEPARATOR}\n⏳ 5h 80%"
        );
        let (content, metadata) = split_metadata_suffix(&duplicated);

        assert_eq!(content, "Context\n");
        assert_eq!(metadata.lines(), ["⏱ 2m 34s", "⏳ 5h 80%"]);
    }

    #[test]
    fn malformed_suffix_does_not_become_refresh_metadata_4806() {
        let block =
            format!("Tasks\n\n{METADATA_SUFFIX_SEPARATOR}\n⏱ quoted duration\nnot metadata");
        assert_eq!(
            completion_footer_metadata_from_block(Some(&block)),
            CompletionFooterMetadata::default()
        );
    }
}
