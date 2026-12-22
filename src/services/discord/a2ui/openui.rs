use super::{Surface, SurfaceError, components, text};
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

pub const OPENUI: &str = "https://openui.com/catalogs/channels";

pub(super) fn display(surface: &Surface, node: &Value) -> Result<String, SurfaceError> {
    let resolve = |value| text(surface.resolve(value)?);
    Ok(match node["component"].as_str() {
        Some("Header") => format!("## {}", resolve(&node["text"])?),
        Some("Context") => format!("-# {}", resolve(&node["text"])?),
        Some("Fields") => components(&node["fields"])?
            .iter()
            .map(|f| {
                Ok(format!(
                    "**{}** {}",
                    resolve(&f["label"])?,
                    resolve(&f["value"])?
                ))
            })
            .collect::<Result<Vec<_>, SurfaceError>>()?
            .join("\n"),
        Some("Table") => table(
            surface.resolve(&node["headers"])?,
            surface.resolve(&node["rows"])?,
        )?,
        _ => return Err(SurfaceError("unsupported component")),
    })
}

pub(super) fn table(headers: &Value, rows: &Value) -> Result<String, SurfaceError> {
    let header = components(headers)?
        .iter()
        .map(|s| text(s).map(str::to_owned))
        .collect::<Result<Vec<_>, _>>()?;
    if header.is_empty() {
        return Err(SurfaceError("missing table headers"));
    }
    let mut widths: Vec<_> = header.iter().map(|s| s.width()).collect();
    let mut grid = vec![header];
    for row in components(rows)? {
        let cells = components(row)?;
        if cells.len() != widths.len() {
            return Err(SurfaceError("table row width mismatch"));
        }
        let cells: Vec<_> = cells
            .iter()
            .map(|cell| {
                cell.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| cell.to_string())
            })
            .collect();
        for (w, s) in widths.iter_mut().zip(&cells) {
            *w = (*w).max(s.width());
        }
        grid.push(cells);
    }
    if widths.len() > 2
        || widths.iter().sum::<usize>() + 3 * (widths.len() - 1) > 32
        || grid
            .iter()
            .flatten()
            .any(|s| s.contains(['\n', '\r', '\t']) || s.contains("```"))
    {
        return Ok(grid
            .iter()
            .skip(1)
            .map(|row| {
                let mut lines = vec![format!("**{}**", row[0])];
                lines.extend(grid[0].iter().zip(row).map(|(k, v)| format!("- {k}: {v}")));
                lines.join("\n")
            })
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let mut lines: Vec<_> = grid
        .iter()
        .map(|row| {
            row.iter()
                .zip(&widths)
                .map(|(s, w)| format!("{s}{}", " ".repeat(w - s.width())))
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect();
    lines.insert(
        1,
        widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("-+-"),
    );
    Ok(format!("```\n{}\n```", lines.join("\n")))
}
