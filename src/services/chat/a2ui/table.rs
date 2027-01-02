use super::surface::{SurfaceError, components, text};
use crate::domain::message_split::UnicodeWidthStr;
use serde_json::Value;

pub(super) fn table(headers: &Value, rows: &Value) -> Result<String, SurfaceError> {
    render_table(headers, rows, false)
}

pub(super) fn markdown_table(headers: &Value, rows: &Value) -> Result<String, SurfaceError> {
    render_table(headers, rows, true)
}

fn render_table(headers: &Value, rows: &Value, markdown: bool) -> Result<String, SurfaceError> {
    let formatted = |cell: &str| markdown && cell.contains(['*', '_', '`', '~', '[', '<', '\\']);
    let headers = components(headers)?;
    if headers.is_empty() {
        return Err(SurfaceError("missing table headers"));
    }
    let mut widths = vec![0; headers.len()];
    let mut grid = Vec::new();
    let mut fixed = headers.len() <= 2;
    for row in std::iter::once(Ok(headers)).chain(components(rows)?.iter().map(components)) {
        let row = row?;
        if row.len() != headers.len() {
            return Err(SurfaceError("table row width mismatch"));
        }
        let mut cells = Vec::new();
        for (cell, width) in row.iter().zip(&mut widths) {
            let mut s = if grid.is_empty() && !markdown {
                text(cell)?.to_owned()
            } else {
                cell.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| cell.to_string())
            };
            fixed &= !formatted(&s)
                && (headers.len() != 2 || s.is_ascii())
                && !s.contains(['\n', '\r', '\t'])
                && !s.contains("```");
            if markdown && s.trim().is_empty() {
                s = "(빈칸)".into();
            }
            *width = (*width).max(s.width());
            cells.push(s);
        }
        grid.push(cells);
    }
    let width = widths.iter().sum::<usize>() + 3 * (headers.len() - 1);
    let mut lines = Vec::new();
    if !fixed || width > 32 {
        for cell in grid.iter_mut().flatten() {
            let value = cell.trim();
            *cell = if value.is_empty() { "-" } else { value }.replace(['\n', '\r'], " ");
        }
        lines.push(format!("-# {}", grid[0].join(" · ")));
        for row in &grid[1..] {
            if formatted(&row[0]) {
                lines.push(row[0].clone());
            } else if markdown {
                lines.push(format!("**{}**", row[0]));
            } else {
                let first = row[0].replace('\\', r"\\").replace('*', r"\*");
                lines.push(format!("**{first}**"));
            }
            if row.len() > 1 {
                static MARKER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                    regex::Regex::new(r"^(?:([0-9]+)(\.)|([-*+>#]))(\s|$)").unwrap()
                });
                let line = row[1..].join(" · ");
                lines.push(MARKER.replace(&line, r"$1\$2$3$4").into_owned());
            }
        }
        return Ok(lines.join("\n"));
    }
    for row in grid {
        let mut cells = Vec::new();
        for (s, w) in row.iter().zip(&widths) {
            cells.push(format!("{s}{}", " ".repeat(w - s.width())));
        }
        lines.push(cells.join(" | "));
    }
    lines.insert(1, "-".repeat(width));
    Ok(format!("```\n{}\n```", lines.join("\n")))
}
