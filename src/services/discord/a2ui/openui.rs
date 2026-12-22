use super::{Surface, SurfaceError, components, text};
use crate::domain::message_split::UnicodeWidthStr;
use serde_json::Value;

pub const OPENUI: &str = "https://openui.com/catalogs/channels";

pub(super) fn display(surface: &Surface, node: &Value) -> Result<String, SurfaceError> {
    let resolve = |value| text(surface.resolve(value)?);
    Ok(match node["component"].as_str() {
        Some("Header") => format!("## {}", resolve(&node["text"])?),
        Some("Context") => format!("-# {}", resolve(&node["text"])?),
        Some("Fields") => {
            let mut lines = Vec::new();
            for f in components(&node["fields"])? {
                let key = resolve(&f["label"])?;
                let value = resolve(&f["value"])?;
                lines.push(format!("**{key}** {value}"));
            }
            lines.join("\n")
        }
        Some("Table") => table(
            surface.resolve(&node["headers"])?,
            surface.resolve(&node["rows"])?,
        )?,
        _ => return Err(SurfaceError("unsupported component")),
    })
}

pub(super) fn table(headers: &Value, rows: &Value) -> Result<String, SurfaceError> {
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
            let s = if grid.is_empty() {
                text(cell)?.to_owned()
            } else {
                cell.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| cell.to_string())
            };
            fixed &= !s.contains(['\n', '\r', '\t']) && !s.contains("```");
            *width = (*width).max(s.width());
            cells.push(s);
        }
        grid.push(cells);
    }
    let width = widths.iter().sum::<usize>() + 3 * (headers.len() - 1);
    let mut lines = Vec::new();
    if !fixed || width > 32 {
        for row in &grid[1..] {
            lines.push(format!("**{}**", row[0]));
            for (key, value) in grid[0].iter().zip(row) {
                lines.push(format!("- {key}: {value}"));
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
