use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

#[derive(Debug, Clone)]
struct HeadingSpan {
    level: usize,
    title: String,
    start_line: usize, // 0-based inclusive
    end_line: usize,   // 0-based exclusive
}

fn parse_sections(lines: &[&str]) -> Vec<HeadingSpan> {
    let mut raw: Vec<(usize, String, usize)> = Vec::new();
    let mut in_fence = false;

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if trimmed.starts_with('#') {
            let level = trimmed.chars().take_while(|&c| c == '#').count();
            if (1..=6).contains(&level) {
                let title = trimmed[level..].trim().to_string();
                if !title.is_empty() {
                    raw.push((level, title, idx));
                }
            }
        }
    }

    let mut spans = Vec::with_capacity(raw.len());
    for (i, (level, title, start_line)) in raw.iter().enumerate() {
        let mut end_line = lines.len();
        for (next_level, _, next_start) in raw.iter().skip(i + 1) {
            if *next_level <= *level {
                end_line = *next_start;
                break;
            }
        }
        spans.push(HeadingSpan {
            level: *level,
            title: title.clone(),
            start_line: *start_line,
            end_line,
        });
    }
    spans
}

pub fn inspect_markdown(path: &Path, display_path: &str) -> Result<String> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read markdown '{}'", display_path))?;
    let lines: Vec<&str> = content.lines().collect();
    let sections = parse_sections(&lines);

    let mut out = format!(
        "# Markdown Inspect: {} ({} lines, {} bytes, {} headings)\n",
        display_path,
        lines.len(),
        content.len(),
        sections.len()
    );
    for (idx, sec) in sections.iter().enumerate() {
        let indent = "  ".repeat(sec.level.saturating_sub(1));
        out.push_str(&format!(
            "{}[{}] {} {} (L{}-L{})\n",
            indent,
            idx + 1,
            "#".repeat(sec.level),
            sec.title,
            sec.start_line + 1,
            sec.end_line
        ));
    }
    Ok(out)
}

pub fn read_markdown_section(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read markdown '{}'", display_path))?;
    let lines: Vec<&str> = content.lines().collect();
    let sections = parse_sections(&lines);

    if let Some(target_heading) = args["section"].as_str() {
        let needle = target_heading.trim().to_lowercase();
        let found = sections
            .iter()
            .find(|s| s.title.to_lowercase().contains(&needle))
            .with_context(|| format!("Heading '{}' not found in '{}'", target_heading, display_path))?;

        let body = lines[found.start_line..found.end_line].join("\n");
        return Ok(format!(
            "# Section '{}' (L{}-L{})\n{}",
            found.title,
            found.start_line + 1,
            found.end_line,
            body
        ));
    }

    if let Some(sec_idx) = args["section_index"].as_u64() {
        let idx = (sec_idx as usize).saturating_sub(1);
        let found = sections
            .get(idx)
            .with_context(|| format!("section_index {} out of range (1..={})", sec_idx, sections.len()))?;
        let body = lines[found.start_line..found.end_line].join("\n");
        return Ok(format!(
            "# Section [{}] '{}' (L{}-L{})\n{}",
            sec_idx,
            found.title,
            found.start_line + 1,
            found.end_line,
            body
        ));
    }

    Ok(content)
}

pub fn create_markdown(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let content = args["content"]
        .as_str()
        .or_else(|| args["markdown"].as_str())
        .unwrap_or("");
    fs::write(path, content)
        .with_context(|| format!("Failed to write markdown '{}'", display_path))?;
    Ok(format!(
        "Created Markdown '{}' ({} bytes)",
        display_path,
        content.len()
    ))
}

pub fn patch_markdown_section(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read markdown '{}'", display_path))?;
    let lines: Vec<&str> = content.lines().collect();
    let sections = parse_sections(&lines);

    let target_heading = args["section"]
        .as_str()
        .context("patch markdown requires `section` heading title")?;
    let new_body = args["new_content"]
        .as_str()
        .or_else(|| args["replace"].as_str())
        .context("patch markdown requires `new_content`")?;

    let needle = target_heading.trim().to_lowercase();
    let found = sections
        .iter()
        .find(|s| s.title.to_lowercase().contains(&needle))
        .with_context(|| format!("Heading '{}' not found in '{}'", target_heading, display_path))?;

    let mut rebuilt = Vec::new();
    rebuilt.extend(lines[..=found.start_line].iter().map(|s| (*s).to_string()));
    for line in new_body.lines() {
        rebuilt.push(line.to_string());
    }
    if found.end_line < lines.len() {
        rebuilt.push(String::new());
        rebuilt.extend(lines[found.end_line..].iter().map(|s| (*s).to_string()));
    }

    let final_text = rebuilt.join("\n") + "\n";
    fs::write(path, &final_text)
        .with_context(|| format!("Failed to write patched markdown '{}'", display_path))?;

    Ok(format!(
        "Patched section '{}' in '{}' (was L{}-L{})",
        found.title,
        display_path,
        found.start_line + 1,
        found.end_line
    ))
}
