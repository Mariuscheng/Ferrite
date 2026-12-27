use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use calamine::{open_workbook_auto, Data, Reader};
use rust_xlsxwriter::{Format, Workbook};
use serde_json::Value;

fn cell_to_string(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Float(f) => {
            if (f.fract()).abs() < f64::EPSILON {
                format!("{}", *f as i64)
            } else {
                format!("{}", f)
            }
        }
        Data::Int(i) => i.to_string(),
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => dt.to_string(),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(e) => format!("#ERR({:?})", e),
    }
}

pub fn inspect_xlsx(path: &Path, display_path: &str) -> Result<String> {
    let mut wb = open_workbook_auto(path)
        .with_context(|| format!("Failed to open spreadsheet '{}'", display_path))?;
    let sheet_names = wb.sheet_names().to_vec();

    let mut out = format!(
        "# XLSX Inspect: {} ({} sheet(s))\n",
        display_path,
        sheet_names.len()
    );

    for name in &sheet_names {
        if let Ok(range) = wb.worksheet_range(name) {
            let (rows, cols) = range.get_size();
            out.push_str(&format!("\n## Sheet '{}' ({} rows x {} cols)\n", name, rows, cols));
            for (r_idx, row) in range.rows().take(4).enumerate() {
                let vals: Vec<String> = row.iter().take(12).map(cell_to_string).collect();
                out.push_str(&format!("Row {}: | {} |\n", r_idx + 1, vals.join(" | ")));
            }
        }
    }

    Ok(out)
}

pub fn read_xlsx(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let mut wb = open_workbook_auto(path)
        .with_context(|| format!("Failed to open spreadsheet '{}'", display_path))?;
    let sheet_names = wb.sheet_names().to_vec();
    let target_sheet = args["sheet"]
        .as_str()
        .map(String::from)
        .or_else(|| sheet_names.first().cloned())
        .context("Workbook contains no sheets")?;

    let range = wb
        .worksheet_range(&target_sheet)
        .with_context(|| format!("Sheet '{}' not found in '{}'", target_sheet, display_path))?;

    let (total_rows, total_cols) = range.get_size();
    let start_row = args["start_row"].as_u64().unwrap_or(1).max(1) as usize;
    let max_rows = args["max_rows"].as_u64().unwrap_or(50).clamp(1, 200) as usize;

    let mut out = format!(
        "# XLSX Sheet '{}' ({} rows x {} cols, showing from row {})\n\n",
        target_sheet, total_rows, total_cols, start_row
    );

    let start_idx = start_row.saturating_sub(1);
    let mut shown = 0usize;
    for (offset, row) in range.rows().skip(start_idx).take(max_rows).enumerate() {
        let vals: Vec<String> = row.iter().map(cell_to_string).collect();
        out.push_str(&format!(
            "{:>4} | {}\n",
            start_row + offset,
            vals.join(" | ")
        ));
        shown += 1;
    }

    if start_idx + shown < total_rows {
        out.push_str(&format!(
            "\n... ({} more rows omitted; pass start_row={} to continue)\n",
            total_rows - (start_idx + shown),
            start_row + shown
        ));
    }

    Ok(out)
}

fn write_json_cell(
    sheet: &mut rust_xlsxwriter::Worksheet,
    row: u32,
    col: u16,
    val: &Value,
    format: Option<&Format>,
) -> Result<()> {
    match val {
        Value::Null => {}
        Value::Bool(b) => {
            if let Some(fmt) = format {
                sheet.write_boolean_with_format(row, col, *b, fmt)?;
            } else {
                sheet.write_boolean(row, col, *b)?;
            }
        }
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if let Some(fmt) = format {
                    sheet.write_number_with_format(row, col, f, fmt)?;
                } else {
                    sheet.write_number(row, col, f)?;
                }
            }
        }
        Value::String(s) => {
            if s.starts_with('=') {
                if let Some(fmt) = format {
                    sheet.write_formula_with_format(row, col, s.as_str(), fmt)?;
                } else {
                    sheet.write_formula(row, col, s.as_str())?;
                }
            } else if let Some(fmt) = format {
                sheet.write_string_with_format(row, col, s, fmt)?;
            } else {
                sheet.write_string(row, col, s)?;
            }
        }
        other => {
            sheet.write_string(row, col, other.to_string())?;
        }
    }
    Ok(())
}

pub fn create_xlsx(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let sheets_arr = args["sheets"]
        .as_array()
        .context("create xlsx requires `sheets` array of { name, headers, rows }")?;
    if sheets_arr.is_empty() {
        anyhow::bail!("`sheets` array cannot be empty");
    }

    let mut wb = Workbook::new();
    let header_fmt = Format::new().set_bold();

    for (idx, sheet_spec) in sheets_arr.iter().enumerate() {
        let sheet = wb.add_worksheet();
        let name = sheet_spec["name"]
            .as_str()
            .unwrap_or(&format!("Sheet{}", idx + 1))
            .to_string();
        sheet.set_name(&name)?;

        let mut row_cursor = 0u32;
        if let Some(headers) = sheet_spec["headers"].as_array() {
            for (c_idx, h) in headers.iter().enumerate() {
                write_json_cell(sheet, row_cursor, c_idx as u16, h, Some(&header_fmt))?;
            }
            row_cursor += 1;
        }

        if let Some(rows) = sheet_spec["rows"].as_array() {
            for row in rows {
                if let Some(cells) = row.as_array() {
                    for (c_idx, val) in cells.iter().enumerate() {
                        write_json_cell(sheet, row_cursor, c_idx as u16, val, None)?;
                    }
                    row_cursor += 1;
                }
            }
        }
    }

    wb.save(path)
        .with_context(|| format!("Failed to save XLSX '{}'", display_path))?;
    Ok(format!(
        "Created XLSX '{}' with {} sheet(s)",
        display_path,
        sheets_arr.len()
    ))
}

/// Patch cells or append rows on an existing `.xlsx` workbook cleanly.
pub fn patch_xlsx(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let mut existing = open_workbook_auto(path)
        .with_context(|| format!("Failed to open XLSX '{}'", display_path))?;
    let sheet_names = existing.sheet_names().to_vec();
    let target_sheet = args["sheet"]
        .as_str()
        .map(String::from)
        .or_else(|| sheet_names.first().cloned())
        .context("Workbook has no sheets")?;

    let mut all_sheets: Vec<(String, Vec<Vec<Value>>)> = Vec::new();
    for name in &sheet_names {
        let mut grid: Vec<Vec<Value>> = Vec::new();
        if let Ok(range) = existing.worksheet_range(name) {
            for row in range.rows() {
                let r_vals = row
                    .iter()
                    .map(|cell| match cell {
                        Data::Empty => Value::Null,
                        Data::Int(i) => serde_json::json!(i),
                        Data::Float(f) => serde_json::json!(f),
                        Data::Bool(b) => serde_json::json!(b),
                        other => Value::String(cell_to_string(other)),
                    })
                    .collect();
                grid.push(r_vals);
            }
        }
        all_sheets.push((name.clone(), grid));
    }

    let (_, grid) = all_sheets
        .iter_mut()
        .find(|(n, _)| *n == target_sheet)
        .with_context(|| format!("Sheet '{}' not found in '{}'", target_sheet, display_path))?;

    let mut modified_cells = 0usize;
    if let Some(cells) = args["cells"].as_array() {
        for cell_patch in cells {
            // 1-based row and col
            let r = cell_patch["row"].as_u64().unwrap_or(1).max(1) as usize - 1;
            let c = cell_patch["col"].as_u64().unwrap_or(1).max(1) as usize - 1;
            let val = cell_patch["value"].clone();
            if grid.len() <= r {
                grid.resize_with(r + 1, Vec::new);
            }
            if grid[r].len() <= c {
                grid[r].resize(c + 1, Value::Null);
            }
            grid[r][c] = val;
            modified_cells += 1;
        }
    }

    let mut appended_rows = 0usize;
    if let Some(rows) = args["append_rows"].as_array() {
        for row in rows {
            if let Some(arr) = row.as_array() {
                grid.push(arr.clone());
                appended_rows += 1;
            }
        }
    }

    let mut wb = Workbook::new();
    for (name, rows) in &all_sheets {
        let ws = wb.add_worksheet();
        ws.set_name(name)?;
        for (r_idx, row) in rows.iter().enumerate() {
            for (c_idx, val) in row.iter().enumerate() {
                write_json_cell(ws, r_idx as u32, c_idx as u16, val, None)?;
            }
        }
    }

    wb.save(path)
        .with_context(|| format!("Failed to save patched XLSX '{}'", display_path))?;

    Ok(format!(
        "Patched XLSX '{}' sheet '{}': {} cell(s) updated, {} row(s) appended",
        display_path, target_sheet, modified_cells, appended_rows
    ))
}

// ===========================================================================
// CSV Helpers
// ===========================================================================

pub fn inspect_csv(path: &Path, display_path: &str) -> Result<String> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read CSV '{}'", display_path))?;
    let lines: Vec<&str> = content.lines().collect();
    let mut out = format!("# CSV Inspect: {} ({} lines)\n", display_path, lines.len());
    for (idx, line) in lines.iter().take(5).enumerate() {
        out.push_str(&format!("Row {}: {}\n", idx + 1, line));
    }
    Ok(out)
}

pub fn read_csv(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read CSV '{}'", display_path))?;
    let lines: Vec<&str> = content.lines().collect();
    let start_row = args["start_row"].as_u64().unwrap_or(1).max(1) as usize;
    let max_rows = args["max_rows"].as_u64().unwrap_or(50).clamp(1, 200) as usize;

    let mut out = format!("# CSV Content: {} ({} lines)\n", display_path, lines.len());
    for (offset, line) in lines
        .iter()
        .skip(start_row.saturating_sub(1))
        .take(max_rows)
        .enumerate()
    {
        out.push_str(&format!("{:>4} | {}\n", start_row + offset, line));
    }
    Ok(out)
}

pub fn create_csv(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let mut lines = Vec::new();
    if let Some(headers) = args["headers"].as_array() {
        lines.push(format_csv_row(headers));
    }
    if let Some(rows) = args["rows"].as_array() {
        for r in rows {
            if let Some(arr) = r.as_array() {
                lines.push(format_csv_row(arr));
            }
        }
    } else if let Some(content) = args["content"].as_str() {
        fs::write(path, content)?;
        return Ok(format!("Created CSV '{}'", display_path));
    }
    fs::write(path, lines.join("\n") + "\n")?;
    Ok(format!(
        "Created CSV '{}' ({} rows)",
        display_path,
        lines.len()
    ))
}

pub fn patch_csv(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let mut content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read CSV '{}'", display_path))?;
    let mut appended = 0usize;
    if let Some(rows) = args["append_rows"].as_array() {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        for r in rows {
            if let Some(arr) = r.as_array() {
                content.push_str(&format_csv_row(arr));
                content.push('\n');
                appended += 1;
            }
        }
    }
    fs::write(path, content)?;
    Ok(format!(
        "Patched CSV '{}': appended {} row(s)",
        display_path, appended
    ))
}

fn format_csv_row(cells: &[Value]) -> String {
    cells
        .iter()
        .map(|v| {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            if s.contains(',') || s.contains('"') || s.contains('\n') {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}
