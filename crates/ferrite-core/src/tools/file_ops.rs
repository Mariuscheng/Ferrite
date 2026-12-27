use crate::tools::{ToolOutputStats, ToolRegistry, ToolResult};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Output budget constants — prevent any single tool call from blowing up
// the LLM context window (Phase 0 Token Economy guardrail).
// ---------------------------------------------------------------------------

/// Default max lines returned by `read_file` when `end_line` is omitted.
pub const READ_FILE_DEFAULT_MAX_LINES: usize = 250;
/// Hard byte cap for `read_file` output even when an explicit line range is requested.
pub const READ_FILE_MAX_BYTES: usize = 32 * 1024;
/// Default byte cap when `end_line` is omitted.
pub const READ_FILE_DEFAULT_MAX_BYTES: usize = 16 * 1024;

/// Default max matches returned by `search_files`.
pub const SEARCH_FILES_DEFAULT_MAX_RESULTS: usize = 50;
/// Hard upper bound for `search_files` `max_results`.
pub const SEARCH_FILES_HARD_MAX_RESULTS: usize = 200;
/// Hard byte cap for `search_files` output.
pub const SEARCH_FILES_MAX_BYTES: usize = 12 * 1024;
/// Max characters per matched line (prevents minified JS/JSON lines from burning tokens).
pub const SEARCH_LINE_MAX_CHARS: usize = 200;

/// Default max entries returned by `list_files`.
pub const LIST_FILES_DEFAULT_MAX_ENTRIES: usize = 100;
/// Hard upper bound for `list_files` `max_entries`.
pub const LIST_FILES_HARD_MAX_ENTRIES: usize = 500;
/// Hard byte cap for `list_files` output.
pub const LIST_FILES_MAX_BYTES: usize = 8 * 1024;

// ---------------------------------------------------------------------------
// Read / Write / Replace / Search / List — file-system tools
// ---------------------------------------------------------------------------

pub async fn tool_read_file(args: Value, workspace_root: &str) -> ToolResult {
    let path = args["path"].as_str().unwrap_or("");

    let full_path = match ToolRegistry::resolve_workspace_path(workspace_root, path, "read_file") {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    match std::fs::read_to_string(&full_path) {
        Ok(content) => {
            let lines: Vec<&str> = content.lines().collect();
            let total_lines = lines.len();
            let raw_bytes = content.len();

            if total_lines == 0 {
                return ToolResult::ok_with_stats(
                    String::new(),
                    ToolOutputStats {
                        raw_bytes,
                        raw_lines: 0,
                        emitted_bytes: 0,
                        emitted_lines: 0,
                        truncated: false,
                    },
                );
            }

            let start_line = args["start_line"].as_u64().unwrap_or(1).max(1) as usize;
            let explicit_end = args["end_line"].as_u64().map(|v| v as usize);
            let byte_limit = if explicit_end.is_some() {
                READ_FILE_MAX_BYTES
            } else {
                READ_FILE_DEFAULT_MAX_BYTES
            };

            let start_idx = start_line.min(total_lines) - 1;
            let requested_end_idx = match explicit_end {
                Some(end) => end.min(total_lines).max(start_idx),
                None => (start_idx + READ_FILE_DEFAULT_MAX_LINES).min(total_lines),
            };

            let mut formatted = String::new();
            let mut emitted_lines = 0usize;
            let mut hit_byte_cap = false;

            for (offset, line) in lines[start_idx..requested_end_idx].iter().enumerate() {
                let rendered = format!("{:>4} | {}\n", start_idx + offset + 1, line);
                if !formatted.is_empty() && formatted.len() + rendered.len() > byte_limit {
                    hit_byte_cap = true;
                    break;
                }
                formatted.push_str(&rendered);
                emitted_lines += 1;
            }

            let last_shown_line = start_idx + emitted_lines;
            let hit_line_cap = explicit_end.is_none() && last_shown_line < total_lines;
            let truncated = hit_byte_cap || hit_line_cap;

            if truncated {
                let remaining_lines = total_lines.saturating_sub(last_shown_line);
                formatted.push_str(&format!(
                    "\n... [truncated: showing lines {}-{} of {} ({} more lines omitted). Call read_file with start_line={} to continue.]\n",
                    start_idx + 1,
                    last_shown_line,
                    total_lines,
                    remaining_lines,
                    last_shown_line + 1
                ));
            }

            let stats = ToolOutputStats {
                raw_bytes,
                raw_lines: total_lines,
                emitted_bytes: formatted.len(),
                emitted_lines,
                truncated,
            };

            ToolResult::ok_with_stats(formatted, stats)
        }
        Err(e) => ToolResult::err(format!("Failed to read file '{}': {}", path, e)),
    }
}

pub async fn tool_write_file(args: Value, workspace_root: &str) -> ToolResult {
    let path = args["path"].as_str().unwrap_or("");
    let content = args["content"].as_str().unwrap_or("");

    let full_path = match ToolRegistry::resolve_workspace_path(workspace_root, path, "write_file") {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    if let Some(parent) = full_path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return ToolResult::err(format!("Failed to create directory: {}", e));
        }
    }

    match std::fs::write(&full_path, content) {
        Ok(_) => ToolResult::ok(format!("Successfully wrote to '{}'", path)),
        Err(e) => ToolResult::err(format!("Failed to write to '{}': {}", path, e)),
    }
}

pub async fn tool_replace_in_file(args: Value, workspace_root: &str) -> ToolResult {
    let path = args["path"].as_str().unwrap_or("");

    let full_path =
        match ToolRegistry::resolve_workspace_path(workspace_root, path, "replace_in_file") {
            Ok(p) => p,
            Err(e) => return ToolResult::err(e),
        };

    // Build the list of (search, replace) pairs
    let mut edits: Vec<(String, String)> = Vec::new();

    // Multi-block mode: diff array
    if let Some(diff_array) = args["diff"].as_array() {
        for (i, item) in diff_array.iter().enumerate() {
            let search = item["search"].as_str().unwrap_or("");
            let replace = item["replace"].as_str().unwrap_or("");
            if search.is_empty() {
                return ToolResult::err(format!(
                    "diff[{}].search is empty — each edit block must have a non-empty 'search' string",
                    i
                ));
            }
            edits.push((search.to_string(), replace.to_string()));
        }
    }

    // Single-block mode (backward compatible)
    if edits.is_empty() {
        let search = args["search"].as_str().unwrap_or("");
        let replace = args["replace"].as_str().unwrap_or("");
        if search.is_empty() {
            return ToolResult::err(
                "Either 'diff' array or non-empty 'search' string must be provided",
            );
        }
        edits.push((search.to_string(), replace.to_string()));
    }

    match std::fs::read_to_string(&full_path) {
        Ok(mut content) => {
            let mut applied = 0_usize;
            let mut details = Vec::new();

            for (i, (search, replace)) in edits.iter().enumerate() {
                if !content.contains(search.as_str()) {
                    return ToolResult::err(format!(
                        "Edit #{} failed: search text not found in '{}'. \
                         The search text must match exactly (whitespace, indentation, and line endings).\n\
                         Search text preview (first 200 chars): {}",
                        i + 1,
                        path,
                        search.chars().take(200).collect::<String>()
                    ));
                }

                let old_line_count = search.lines().count();
                let new_line_count = replace.lines().count();
                let line_delta = new_line_count as isize - old_line_count as isize;

                content = content.replacen(search.as_str(), replace.as_str(), 1);
                applied += 1;

                let line_info = if line_delta == 0 {
                    format!("{} line(s) modified", old_line_count)
                } else if line_delta > 0 {
                    format!(
                        "{} → {} lines (+{})",
                        old_line_count, new_line_count, line_delta
                    )
                } else {
                    format!(
                        "{} → {} lines ({})",
                        old_line_count, new_line_count, line_delta
                    )
                };

                details.push(format!(
                    "  Edit #{}: {} — {}",
                    i + 1,
                    line_info,
                    describe_change(search, replace)
                ));
            }

            match std::fs::write(&full_path, &content) {
                Ok(_) => {
                    let summary = format!(
                        "✅ Replaced in '{}': {} edit(s) applied.\n{}",
                        path,
                        applied,
                        details.join("\n")
                    );
                    ToolResult::ok(summary)
                }
                Err(e) => ToolResult::err(format!("Failed to write to '{}': {}", path, e)),
            }
        }
        Err(e) => ToolResult::err(format!("Failed to read file '{}': {}", path, e)),
    }
}

/// Produce a short human-readable summary of what changed in an edit.
fn describe_change(search: &str, replace: &str) -> String {
    if replace.is_empty() {
        return "deleted".to_string();
    }
    if search.is_empty() || search == replace {
        return "unchanged".to_string();
    }

    let old_first = search.lines().next().unwrap_or("").trim();
    let new_first = replace.lines().next().unwrap_or("").trim();

    if old_first.is_empty() && !new_first.is_empty() {
        return format!("added '{}'", new_first.chars().take(30).collect::<String>());
    }
    if old_first == new_first {
        return "modified".to_string();
    }
    format!(
        "'{}' → '{}'",
        old_first.chars().take(20).collect::<String>(),
        new_first.chars().take(20).collect::<String>()
    )
}

/// Run the blocking recursive file search off the async executor so a large
/// workspace scan doesn't stall the event loop.
pub async fn tool_search_files(args: Value, workspace_root: String) -> ToolResult {
    match tokio::task::spawn_blocking(move || tool_search_files_sync(&args, &workspace_root)).await
    {
        Ok(result) => result,
        Err(e) => ToolResult::err(format!("search_files 執行失敗: {}", e)),
    }
}

struct SearchAccumulator {
    max_results: usize,
    emitted: Vec<String>,
    emitted_bytes: usize,
    total_matches: usize,
    raw_bytes: usize,
    truncated: bool,
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn tool_search_files_sync(args: &Value, workspace_root: &str) -> ToolResult {
    let pattern = args["pattern"].as_str().unwrap_or("");
    let search_path = args["path"].as_str().unwrap_or(".");
    let file_pattern = args["file_pattern"].as_str();
    let max_results = args["max_results"]
        .as_u64()
        .map(|v| (v as usize).clamp(1, SEARCH_FILES_HARD_MAX_RESULTS))
        .unwrap_or(SEARCH_FILES_DEFAULT_MAX_RESULTS);

    let full_path =
        match ToolRegistry::resolve_workspace_path(workspace_root, search_path, "search_files") {
            Ok(p) => p,
            Err(e) => return ToolResult::err(e),
        };

    let regex = match regex_lite::Regex::new(pattern) {
        Ok(r) => r,
        Err(e) => return ToolResult::err(format!("Invalid regex pattern: {}", e)),
    };

    let mut acc = SearchAccumulator {
        max_results,
        emitted: Vec::new(),
        emitted_bytes: 0,
        total_matches: 0,
        raw_bytes: 0,
        truncated: false,
    };

    if let Err(e) = search_recursive(&full_path, &regex, file_pattern, &mut acc) {
        return ToolResult::err(format!("Search failed: {}", e));
    }

    let mut output = acc.emitted.join("\n");
    if acc.truncated {
        output.push_str(&format!(
            "\n... [truncated: showing {} of {} matches. Narrow path, file_pattern, or regex.]",
            acc.emitted.len(),
            acc.total_matches
        ));
    }

    let stats = ToolOutputStats {
        raw_bytes: acc.raw_bytes,
        raw_lines: acc.total_matches,
        emitted_bytes: output.len(),
        emitted_lines: acc.emitted.len(),
        truncated: acc.truncated,
    };

    ToolResult::ok_with_stats(output, stats)
}

fn search_recursive(
    dir: &std::path::Path,
    regex: &regex_lite::Regex,
    file_pattern: Option<&str>,
    acc: &mut SearchAccumulator,
) -> std::io::Result<()> {
    use std::io::Read;

    if !dir.is_dir() {
        return Ok(());
    }

    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();

        if path.is_dir() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if name == "target" || name == "node_modules" || name.starts_with('.') {
                continue;
            }
            search_recursive(&path, regex, file_pattern, acc)?;
        } else if path.is_file() {
            let filename = path.file_name().unwrap_or_default().to_string_lossy();

            if let Some(fp) = file_pattern {
                if !glob_match(fp, &filename) {
                    continue;
                }
            }

            if let Ok(mut file) = std::fs::File::open(&path) {
                let mut content = String::new();
                if file.read_to_string(&mut content).is_ok() {
                    for (line_num, line) in content.lines().enumerate() {
                        if regex.is_match(line) {
                            acc.total_matches += 1;
                            let raw_entry =
                                format!("{}:{}: {}", path.display(), line_num + 1, line);
                            acc.raw_bytes = acc.raw_bytes.saturating_add(raw_entry.len() + 1);

                            if !acc.truncated {
                                let clipped_line = if line.chars().count() > SEARCH_LINE_MAX_CHARS {
                                    truncate_chars(line, SEARCH_LINE_MAX_CHARS)
                                } else {
                                    line.to_string()
                                };
                                let entry_str = format!(
                                    "{}:{}: {}",
                                    path.display(),
                                    line_num + 1,
                                    clipped_line
                                );
                                if acc.emitted.len() >= acc.max_results
                                    || (!acc.emitted.is_empty()
                                        && acc.emitted_bytes + entry_str.len() + 1
                                            > SEARCH_FILES_MAX_BYTES)
                                {
                                    acc.truncated = true;
                                } else {
                                    acc.emitted_bytes += entry_str.len() + 1;
                                    acc.emitted.push(entry_str);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

fn glob_match(pattern: &str, filename: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if pattern.starts_with("*.") {
        return filename.ends_with(&pattern[1..]);
    }
    filename.contains(pattern.trim_matches('*'))
}

/// Run the blocking recursive directory listing off the async executor.
pub async fn tool_list_files(args: Value, workspace_root: String) -> ToolResult {
    match tokio::task::spawn_blocking(move || tool_list_files_sync(&args, &workspace_root)).await {
        Ok(result) => result,
        Err(e) => ToolResult::err(format!("list_files 執行失敗: {}", e)),
    }
}

struct ListAccumulator {
    max_entries: usize,
    emitted: Vec<String>,
    emitted_bytes: usize,
    total_entries: usize,
    raw_bytes: usize,
    truncated: bool,
}

fn tool_list_files_sync(args: &Value, workspace_root: &str) -> ToolResult {
    let path = args["path"].as_str().unwrap_or(".");
    let recursive = args["recursive"].as_bool().unwrap_or(false);
    let max_entries = args["max_entries"]
        .as_u64()
        .map(|v| (v as usize).clamp(1, LIST_FILES_HARD_MAX_ENTRIES))
        .unwrap_or(LIST_FILES_DEFAULT_MAX_ENTRIES);

    let full_path =
        match ToolRegistry::resolve_workspace_path(workspace_root, path, "list_files") {
            Ok(p) => p,
            Err(e) => return ToolResult::err(e),
        };

    let mut acc = ListAccumulator {
        max_entries,
        emitted: Vec::new(),
        emitted_bytes: 0,
        total_entries: 0,
        raw_bytes: 0,
        truncated: false,
    };

    if let Err(e) = list_recursive(&full_path, recursive, 0, &mut acc) {
        return ToolResult::err(format!("Failed to list files: {}", e));
    }

    let mut output = acc.emitted.join("\n");
    if acc.truncated {
        let omitted = acc.total_entries.saturating_sub(acc.emitted.len());
        output.push_str(&format!(
            "\n... [truncated: showing {} of {} entries ({} omitted). Narrow `path` or increase `max_entries`.]",
            acc.emitted.len(),
            acc.total_entries,
            omitted
        ));
    }

    let stats = ToolOutputStats {
        raw_bytes: acc.raw_bytes,
        raw_lines: acc.total_entries,
        emitted_bytes: output.len(),
        emitted_lines: acc.emitted.len(),
        truncated: acc.truncated,
    };

    ToolResult::ok_with_stats(output, stats)
}

/// Maximum recursion depth for `list_files` to prevent stack overflow.
const MAX_LIST_DEPTH: usize = 20;

fn list_recursive(
    dir: &std::path::Path,
    recursive: bool,
    depth: usize,
    acc: &mut ListAccumulator,
) -> std::io::Result<()> {
    if !dir.is_dir() || depth > MAX_LIST_DEPTH {
        return Ok(());
    }

    let indent = "  ".repeat(depth);

    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();

        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }

        let rendered = if path.is_dir() {
            format!("{}{}/", indent, name)
        } else {
            format!("{}{}", indent, name)
        };

        acc.total_entries += 1;
        acc.raw_bytes = acc.raw_bytes.saturating_add(rendered.len() + 1);

        if !acc.truncated {
            if acc.emitted.len() >= acc.max_entries
                || (!acc.emitted.is_empty()
                    && acc.emitted_bytes + rendered.len() + 1 > LIST_FILES_MAX_BYTES)
            {
                acc.truncated = true;
            } else {
                acc.emitted_bytes += rendered.len() + 1;
                acc.emitted.push(rendered);
            }
        }

        if path.is_dir() && recursive {
            list_recursive(&path, recursive, depth + 1, acc)?;
        }
    }

    Ok(())
}
