use std::collections::HashSet;
use std::str::FromStr;

use crate::storage::{BlobStore, ShadowSnapshotStore};
use crate::tools::{ToolDefinition, ToolEvent, ToolEventSink, ToolGroup, ToolName, ToolResult};
use serde_json::Value;

/// Registry of available tools for the AI agent, partitioned into lazy-loaded `ToolGroup`s.
pub struct ToolRegistry {
    tools: Vec<ToolDefinition>,
    enabled_groups: HashSet<ToolGroup>,
    event_sink: Option<ToolEventSink>,
    shell_template: String,
    blob_store: BlobStore,
    snapshot_store: ShadowSnapshotStore,
    ollama_endpoint: String,
    vision_model: String,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        let execute_desc = if cfg!(target_os = "windows") {
            "Execute a shell command via `cmd.exe` and return bounded output.".to_string()
        } else {
            "Execute a shell command via `sh` and return bounded output.".to_string()
        };

        let tools = vec![
            // ── Core (always enabled) ───────────────────────────────────────
            ToolDefinition {
                name: "read_file".into(),
                description: "Read a line-bounded range of a text file (default max 250 lines / 16 KB).".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path relative to workspace root" },
                        "start_line": { "type": "integer", "description": "Optional 1-based start line" },
                        "end_line": { "type": "integer", "description": "Optional inclusive end line" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "write_file".into(),
                description: "Create a new text file (or overwrite when explicitly needed). Automatically captures a shadow snapshot.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path relative to workspace root" },
                        "content": { "type": "string", "description": "File content" }
                    },
                    "required": ["path", "content"]
                }),
            },
            ToolDefinition {
                name: "replace_in_file".into(),
                description: "Exact string replacement in an existing file. Prefer `diff` array for multiple edits in one call.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path relative to workspace root" },
                        "diff": {
                            "type": "array",
                            "description": "Array of {search, replace} pairs applied sequentially",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "search": { "type": "string" },
                                    "replace": { "type": "string" }
                                },
                                "required": ["search", "replace"]
                            }
                        },
                        "search": { "type": "string", "description": "Single-block search text" },
                        "replace": { "type": "string", "description": "Single-block replacement text" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "search_files".into(),
                description: "Regex search across workspace files (default max 50 matches).".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string", "description": "Regex pattern" },
                        "path": { "type": "string", "description": "Directory relative to workspace root" },
                        "file_pattern": { "type": "string", "description": "Optional glob filter (e.g. '*.rs')" },
                        "max_results": { "type": "integer", "description": "Optional max matches (default 50, max 200)" }
                    },
                    "required": ["pattern"]
                }),
            },
            ToolDefinition {
                name: "list_files".into(),
                description: "List files and directories in a workspace path (default max 100 entries).".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Directory relative to workspace root" },
                        "recursive": { "type": "boolean", "description": "List recursively" },
                        "max_entries": { "type": "integer", "description": "Optional max entries (default 100, max 500)" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "read_blob".into(),
                description: "Read a line-bounded slice from an offloaded output stored as @blob:<id>.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "blob_id": { "type": "string", "description": "Blob identifier or @blob:<id>" },
                        "start_line": { "type": "integer", "description": "1-based start line (default 1)" },
                        "max_lines": { "type": "integer", "description": "Max lines to read (default 120, max 300)" }
                    },
                    "required": ["blob_id"]
                }),
            },
            ToolDefinition {
                name: "enable_toolset".into(),
                description: "Lazily activate additional domain tool groups on demand ('document' for PDF/DOCX/XLSX/PPTX/MD, 'image' for local image editing/SVG/Ollama Vision, 'code' for AST/diff/shell, or 'all').".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "group": {
                            "type": "string",
                            "enum": ["code", "document", "image", "all"],
                            "description": "Toolset group to enable"
                        }
                    },
                    "required": ["group"]
                }),
            },
            // ── Code Engine ─────────────────────────────────────────────────
            ToolDefinition {
                name: "code_outline".into(),
                description: "Extract AST symbol outline (functions, structs, classes, methods with line ranges) using tree-sitter. Use before read_file to save tokens.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Source file path relative to workspace root" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "repo_map".into(),
                description: "Build a compact .gitignore-aware map of workspace source files and their top-level symbols.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Optional subdirectory relative to workspace root (default '.')" },
                        "max_files": { "type": "integer", "description": "Max source files (default 50, max 200)" }
                    },
                    "required": []
                }),
            },
            ToolDefinition {
                name: "execute_command".into(),
                description: execute_desc,
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "Command to execute" },
                        "working_dir": { "type": "string", "description": "Optional working directory" }
                    },
                    "required": ["command"]
                }),
            },
            ToolDefinition {
                name: "create_project".into(),
                description: "Scaffold a new project (rust, typescript, python, web).".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "project_type": { "type": "string" },
                        "name": { "type": "string" },
                        "path": { "type": "string" }
                    },
                    "required": ["project_type", "name", "path"]
                }),
            },
            ToolDefinition {
                name: "compile".into(),
                description: "Compile the project and report errors.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "Build command (e.g. 'cargo build')" }
                    },
                    "required": ["command"]
                }),
            },
            ToolDefinition {
                name: "run_tests".into(),
                description: "Run the project's test suite.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "Test command (e.g. 'cargo test')" }
                    },
                    "required": ["command"]
                }),
            },
            ToolDefinition {
                name: "apply_diff".into(),
                description: "Apply a unified diff patch with dry_run preview, fuzz matching, and automatic shadow snapshot.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "patch": { "type": "string", "description": "Unified diff content" },
                        "dry_run": { "type": "boolean", "description": "Preview without writing (default false)" },
                        "fuzz": { "type": "integer", "description": "Context fuzz tolerance (default 3)" }
                    },
                    "required": ["patch"]
                }),
            },
            ToolDefinition {
                name: "list_diff".into(),
                description: "List files with shadow snapshots or pending diffs.".into(),
                parameters: serde_json::json!({ "type": "object", "properties": {}, "required": [] }),
            },
            ToolDefinition {
                name: "get_file_diff".into(),
                description: "Get unified diff for a file against its latest shadow snapshot.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "File path relative to workspace root" }
                    },
                    "required": ["path"]
                }),
            },
            // ── Document Engine (lazy-loaded) ───────────────────────────────
            ToolDefinition {
                name: "doc_inspect".into(),
                description: "Inspect structure of MD/DOCX/PPTX/XLSX/CSV/PDF (headings, sheets, slide list, page count) without dumping full text or XML.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Document path relative to workspace root" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "doc_read".into(),
                description: "Read a targeted slice of MD/DOCX/PPTX/XLSX/CSV/PDF (by section, sheet/start_row, start_slide/end_slide, start_para/end_para, or start_page/end_page).".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "section": { "type": "string", "description": "Markdown heading title" },
                        "section_index": { "type": "integer", "description": "1-based Markdown heading index" },
                        "sheet": { "type": "string", "description": "XLSX sheet name" },
                        "start_row": { "type": "integer" },
                        "max_rows": { "type": "integer" },
                        "start_para": { "type": "integer" },
                        "end_para": { "type": "integer" },
                        "start_slide": { "type": "integer" },
                        "end_slide": { "type": "integer" },
                        "start_page": { "type": "integer" },
                        "end_page": { "type": "integer" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "doc_create".into(),
                description: "Create a structured Markdown, DOCX, PPTX, XLSX, CSV, or PDF document from concise JSON/Markdown.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Output document path" },
                        "format": { "type": "string", "description": "Optional format override (md/docx/pptx/xlsx/csv/pdf)" },
                        "title": { "type": "string" },
                        "content": { "type": "string" },
                        "paragraphs": { "type": "array" },
                        "slides": { "type": "array" },
                        "sheets": { "type": "array" },
                        "headers": { "type": "array" },
                        "rows": { "type": "array" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "doc_patch".into(),
                description: "Surgically edit an existing MD (section), DOCX/PPTX (style-preserving text replace), XLSX (cells/append_rows), or CSV without rewriting the entire file.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "section": { "type": "string" },
                        "new_content": { "type": "string" },
                        "search": { "type": "string" },
                        "replace": { "type": "string" },
                        "slide": { "type": "integer", "description": "Optional 1-based slide number for PPTX" },
                        "sheet": { "type": "string", "description": "Optional sheet name for XLSX" },
                        "cells": { "type": "array", "description": "Array of {row, col, value} (1-based) for XLSX" },
                        "append_rows": { "type": "array", "description": "Rows to append for XLSX/CSV" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "pdf_merge".into(),
                description: "Merge multiple PDF files into one locally (0 LLM tokens).".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "inputs": { "type": "array", "items": { "type": "string" } },
                        "output": { "type": "string" }
                    },
                    "required": ["inputs", "output"]
                }),
            },
            ToolDefinition {
                name: "pdf_split".into(),
                description: "Extract specific 1-based page numbers from a PDF into a new PDF locally.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "input": { "type": "string" },
                        "pages": { "type": "array", "items": { "type": "integer" } },
                        "output": { "type": "string" }
                    },
                    "required": ["input", "pages", "output"]
                }),
            },
            // ── Image Engine (lazy-loaded) ──────────────────────────────────
            ToolDefinition {
                name: "image_inspect".into(),
                description: "Inspect image dimensions, format, file size, and average color locally (0 Vision tokens).".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "image_edit".into(),
                description: "Apply an ordered local image editing pipeline (`ops`: resize, crop, rotate, flip, adjust, pad) and convert format/quality in one tool call.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "input": { "type": "string" },
                        "output": { "type": "string" },
                        "ops": { "type": "array", "description": "Array of {op: 'resize'|'crop'|'rotate'|'flip'|'adjust'|'pad', ...}" },
                        "quality": { "type": "integer", "description": "JPEG quality 1-100 (default 85)" }
                    },
                    "required": ["input", "output", "ops"]
                }),
            },
            ToolDefinition {
                name: "image_composite".into(),
                description: "Overlay a watermark/logo onto a base image OR stitch multiple images horizontally/vertically.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "mode": { "type": "string", "enum": ["overlay", "stitch"] },
                        "base": { "type": "string" },
                        "overlay": { "type": "string" },
                        "inputs": { "type": "array", "items": { "type": "string" } },
                        "output": { "type": "string" },
                        "position": { "type": "string", "description": "top-left|top-right|bottom-left|bottom-right|center" },
                        "opacity": { "type": "number" },
                        "scale": { "type": "number" },
                        "direction": { "type": "string", "description": "horizontal|vertical for stitch" },
                        "gap": { "type": "integer" },
                        "color": { "type": "string" }
                    },
                    "required": ["mode", "output"]
                }),
            },
            ToolDefinition {
                name: "image_annotate".into(),
                description: "Draw highlight boxes (`rect`), redaction bars (`fill`), or pixelate/mosaic regions (`mosaic`) onto an image.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "input": { "type": "string" },
                        "output": { "type": "string" },
                        "annotations": { "type": "array", "description": "Array of {type: 'rect'|'fill'|'mosaic', x, y, width, height, color?, thickness?, block_size?}" }
                    },
                    "required": ["input", "output", "annotations"]
                }),
            },
            ToolDefinition {
                name: "image_batch".into(),
                description: "Batch-apply an `ops` editing pipeline across all images in a folder in ONE tool call.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "input_dir": { "type": "string" },
                        "output_dir": { "type": "string" },
                        "ops": { "type": "array" },
                        "format": { "type": "string", "description": "Optional target format (png/jpg/webp)" },
                        "quality": { "type": "integer" }
                    },
                    "required": ["input_dir", "output_dir", "ops"]
                }),
            },
            ToolDefinition {
                name: "svg_to_png".into(),
                description: "Render an SVG file or inline SVG (e.g. exported from mermaid.js) into a crisp high-DPI PNG locally.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "svg_path": { "type": "string", "description": "Path to .svg file relative to workspace" },
                        "svg": { "type": "string", "description": "Or inline SVG XML string" },
                        "output": { "type": "string", "description": "Output .png path" },
                        "scale": { "type": "number", "description": "DPI scale factor (default 2.0)" },
                        "background": { "type": "string", "description": "Optional hex background color (e.g. '#FFFFFF')" }
                    },
                    "required": ["output"]
                }),
            },
            ToolDefinition {
                name: "image_understand".into(),
                description: "Analyze an image using local Ollama VLM ($0 API cost) with automatic low/high-res downscaling and optional crop zoom.".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "question": { "type": "string", "description": "What to inspect or extract from the image" },
                        "detail": { "type": "string", "enum": ["low", "high"], "description": "low=768px (default), high=1536px" },
                        "crop": { "type": "object", "description": "Optional {x, y, width, height} zoom region" }
                    },
                    "required": ["path", "question"]
                }),
            },
        ];

        let shell_template = if cfg!(target_os = "windows") {
            "cmd /C {cmd}".to_string()
        } else {
            "sh -c {cmd}".to_string()
        };

        let mut enabled_groups = HashSet::new();
        enabled_groups.insert(ToolGroup::Core);
        enabled_groups.insert(ToolGroup::Code);

        Self {
            tools,
            enabled_groups,
            event_sink: None,
            shell_template,
            blob_store: BlobStore::default_store(),
            snapshot_store: ShadowSnapshotStore::default_store(),
            ollama_endpoint: "http://localhost:11434".to_string(),
            vision_model: "qwen2.5vl".to_string(),
        }
    }

    pub fn with_event_sink(event_sink: ToolEventSink) -> Self {
        let mut registry = Self::new();
        registry.event_sink = Some(event_sink);
        registry
    }

    /// Get all registered tool definitions across every group.
    pub fn get_definitions(&self) -> &[ToolDefinition] {
        &self.tools
    }

    /// Get only the currently active tool definitions (Lazy Tool Groups).
    /// Keeps native tool JSON schemas small until `document` or `image` is enabled.
    pub fn get_active_definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .iter()
            .filter(|def| {
                ToolName::from_str(&def.name)
                    .map(|t| self.enabled_groups.contains(&t.group()))
                    .unwrap_or(true)
            })
            .cloned()
            .collect()
    }

    /// Enable a toolset group on demand. Returns true if newly enabled.
    pub fn enable_group(&mut self, group: ToolGroup) -> bool {
        self.enabled_groups.insert(group)
    }

    pub fn enabled_groups(&self) -> &HashSet<ToolGroup> {
        &self.enabled_groups
    }

    pub fn set_vision_config(&mut self, ollama_endpoint: String, vision_model: String) {
        self.ollama_endpoint = ollama_endpoint;
        self.vision_model = vision_model;
    }

    pub fn emit_event(&self, event: ToolEvent) {
        if let Some(event_sink) = &self.event_sink {
            event_sink(event);
        }
    }

    pub fn set_shell_template(&mut self, template: String) {
        self.shell_template = template;
    }

    pub fn shell_template(&self) -> &str {
        &self.shell_template
    }

    pub fn set_blob_store(&mut self, blob_store: BlobStore) {
        self.blob_store = blob_store;
    }

    pub fn blob_store(&self) -> &BlobStore {
        &self.blob_store
    }

    pub fn set_snapshot_store(&mut self, snapshot_store: ShadowSnapshotStore) {
        self.snapshot_store = snapshot_store;
    }

    pub fn snapshot_store(&self) -> &ShadowSnapshotStore {
        &self.snapshot_store
    }

    /// Resolve a user-supplied path safely within the workspace root.
    pub fn resolve_workspace_path(
        workspace_root: &str,
        user_path: &str,
        tool_name: &str,
    ) -> Result<std::path::PathBuf, String> {
        let root = std::path::Path::new(workspace_root);

        let normalized = user_path.replace('\\', "/");
        if normalized.starts_with('/')
            || (normalized.len() > 2 && normalized.as_bytes()[1] == b':')
        {
            return Err(format!("[{}] 不允許使用絕對路徑: '{}'", tool_name, user_path));
        }

        let mut components: Vec<&str> = Vec::new();
        for segment in normalized.split('/') {
            match segment {
                "" | "." => continue,
                ".." => {
                    if components.is_empty() {
                        return Err(format!(
                            "[{}] 路徑 '{}' 試圖存取工作區以外的檔案。這是不允許的。",
                            tool_name, user_path
                        ));
                    }
                    components.pop();
                }
                other => components.push(other),
            }
        }

        let relative: std::path::PathBuf = components.iter().collect();
        let full = root.join(&relative);

        let canonical_root = root.canonicalize().map_err(|e| {
            format!(
                "[{}] 無法存取工作區根目錄 '{}': {}",
                tool_name, workspace_root, e
            )
        })?;

        if full.exists() {
            let canonical_full = full
                .canonicalize()
                .map_err(|e| format!("[{}] 無法解析路徑 '{}': {}", tool_name, user_path, e))?;
            if !canonical_full.starts_with(&canonical_root) {
                return Err(format!(
                    "[{}] 路徑 '{}' 試圖存取工作區以外的檔案。這是不允許的。",
                    tool_name, user_path
                ));
            }
            return Ok(canonical_full);
        }

        let canonical_full = root.join(&relative);
        if let Some(parent) = canonical_full.parent() {
            if parent.exists() {
                let canonical_parent = parent.canonicalize().map_err(|e| {
                    format!(
                        "[{}] 無法解析路徑 '{}' 的父目錄: {}",
                        tool_name, user_path, e
                    )
                })?;
                if !canonical_parent.starts_with(&canonical_root) {
                    return Err(format!(
                        "[{}] 路徑 '{}' 試圖存取工作區以外的檔案。這是不允許的。",
                        tool_name, user_path
                    ));
                }
            }
        }

        Ok(canonical_full)
    }

    fn snapshot_single(&self, workspace_root: &str, rel_path: &str, tool: &str) {
        if !rel_path.is_empty() {
            let _ = self.snapshot_store.capture_before_edit(
                workspace_root,
                &[rel_path],
                tool,
                &format!("{} {}", tool, rel_path),
            );
        }
    }

    /// Execute a tool by its enum name.
    pub async fn execute(&self, name: ToolName, args: Value, workspace_root: &str) -> ToolResult {
        match name {
            ToolName::ReadFile => crate::tools::file_ops::tool_read_file(args, workspace_root).await,
            ToolName::WriteFile => {
                if let Some(rel) = args["path"].as_str() {
                    self.snapshot_single(workspace_root, rel, "write_file");
                }
                crate::tools::file_ops::tool_write_file(args, workspace_root).await
            }
            ToolName::ReplaceInFile => {
                if let Some(rel) = args["path"].as_str() {
                    self.snapshot_single(workspace_root, rel, "replace_in_file");
                }
                crate::tools::file_ops::tool_replace_in_file(args, workspace_root).await
            }
            ToolName::SearchFiles => {
                crate::tools::file_ops::tool_search_files(args, workspace_root.to_string()).await
            }
            ToolName::ListFiles => {
                crate::tools::file_ops::tool_list_files(args, workspace_root.to_string()).await
            }
            ToolName::ReadBlob => {
                let blob_id = args["blob_id"].as_str().unwrap_or("");
                let start_line = args["start_line"].as_u64().unwrap_or(1) as usize;
                let max_lines = args["max_lines"].as_u64().unwrap_or(120) as usize;
                match self.blob_store.read_slice(blob_id, start_line, max_lines) {
                    Ok(slice) => {
                        let mut out = slice.content;
                        if slice.has_more {
                            out.push_str(&format!(
                                "\n... [blob @blob:{} lines {}-{} of {}. Call read_blob with start_line={} for more.]\n",
                                slice.blob_id,
                                slice.start_line,
                                slice.end_line,
                                slice.total_lines,
                                slice.end_line + 1
                            ));
                        }
                        ToolResult::ok(out)
                    }
                    Err(e) => ToolResult::err(format!("Failed to read blob '{}': {}", blob_id, e)),
                }
            }
            ToolName::EnableToolset => {
                // Handled mutably by CodingAgent; if invoked directly on registry, report info.
                let group = args["group"].as_str().unwrap_or("all");
                ToolResult::ok(format!("Toolset '{}' activation acknowledged.", group))
            }

            // ── Code Engine ─────────────────────────────────────────────────
            ToolName::CodeOutline => {
                let rel = args["path"].as_str().unwrap_or("");
                let full = match Self::resolve_workspace_path(workspace_root, rel, "code_outline") {
                    Ok(p) => p,
                    Err(e) => return ToolResult::err(e),
                };
                match ferrite_tools_code::outline_file(&full, rel) {
                    Ok(outline) => ToolResult::ok(outline.format_compact()),
                    Err(e) => ToolResult::err(format!("code_outline failed: {}", e)),
                }
            }
            ToolName::RepoMap => {
                let rel = args["path"].as_str().unwrap_or(".");
                let max_files = args["max_files"]
                    .as_u64()
                    .map(|v| v as usize)
                    .unwrap_or(ferrite_tools_code::REPO_MAP_DEFAULT_MAX_FILES);
                let full = match Self::resolve_workspace_path(workspace_root, rel, "repo_map") {
                    Ok(p) => p,
                    Err(e) => return ToolResult::err(e),
                };
                match ferrite_tools_code::build_repo_map(
                    &full,
                    max_files,
                    ferrite_tools_code::REPO_MAP_DEFAULT_MAX_BYTES,
                ) {
                    Ok(map) => ToolResult::ok(map),
                    Err(e) => ToolResult::err(format!("repo_map failed: {}", e)),
                }
            }
            ToolName::ExecuteCommand => {
                crate::tools::command::tool_execute_command(
                    self,
                    name.as_str(),
                    args,
                    workspace_root,
                )
                .await
            }
            ToolName::CreateProject => {
                crate::tools::project::tool_create_project(args, workspace_root).await
            }
            ToolName::Compile => {
                crate::tools::command::tool_execute_command(
                    self,
                    name.as_str(),
                    serde_json::json!({"command": args["command"].as_str().unwrap_or("cargo build")}),
                    workspace_root,
                )
                .await
            }
            ToolName::RunTests => {
                crate::tools::command::tool_execute_command(
                    self,
                    name.as_str(),
                    serde_json::json!({"command": args["command"].as_str().unwrap_or("cargo test")}),
                    workspace_root,
                )
                .await
            }
            ToolName::ApplyDiff => {
                let is_dry_run = args["dry_run"].as_bool().unwrap_or(false);
                if !is_dry_run {
                    if let Some(patch) = args["patch"].as_str() {
                        if let Ok(diffs) = crate::tools::diff_ops::parse_unified_diff(patch) {
                            let rels: Vec<&str> =
                                diffs.iter().map(|d| d.new_path.as_str()).collect();
                            if !rels.is_empty() {
                                let _ = self.snapshot_store.capture_before_edit(
                                    workspace_root,
                                    &rels,
                                    "apply_diff",
                                    &format!("apply_diff ({} file(s))", rels.len()),
                                );
                            }
                        }
                    }
                }
                crate::tools::diff_ops::tool_apply_diff(args, workspace_root).await
            }
            ToolName::ListDiff => {
                crate::tools::diff_ops::tool_list_diff(args, workspace_root).await
            }
            ToolName::GetFileDiff => {
                if let Some(rel) = args["path"].as_str().filter(|p| !p.is_empty()) {
                    if let Ok(patch) = self
                        .snapshot_store
                        .diff_latest_for_file(workspace_root, rel)
                    {
                        return ToolResult::ok(
                            serde_json::json!({ "path": rel, "patch": patch }).to_string(),
                        );
                    }
                }
                crate::tools::diff_ops::tool_get_file_diff(args, workspace_root).await
            }

            // ── Document Engine ─────────────────────────────────────────────
            ToolName::DocInspect => {
                let rel = args["path"].as_str().unwrap_or("");
                let full = match Self::resolve_workspace_path(workspace_root, rel, "doc_inspect") {
                    Ok(p) => p,
                    Err(e) => return ToolResult::err(e),
                };
                match ferrite_tools_doc::inspect_document(&full, rel) {
                    Ok(out) => ToolResult::ok(out),
                    Err(e) => ToolResult::err(format!("doc_inspect failed: {}", e)),
                }
            }
            ToolName::DocRead => {
                let rel = args["path"].as_str().unwrap_or("");
                let full = match Self::resolve_workspace_path(workspace_root, rel, "doc_read") {
                    Ok(p) => p,
                    Err(e) => return ToolResult::err(e),
                };
                match ferrite_tools_doc::read_document(&full, rel, &args) {
                    Ok(out) => ToolResult::ok(out),
                    Err(e) => ToolResult::err(format!("doc_read failed: {}", e)),
                }
            }
            ToolName::DocCreate => {
                let rel = args["path"].as_str().unwrap_or("");
                let full = match Self::resolve_workspace_path(workspace_root, rel, "doc_create") {
                    Ok(p) => p,
                    Err(e) => return ToolResult::err(e),
                };
                self.snapshot_single(workspace_root, rel, "doc_create");
                match ferrite_tools_doc::create_document(&full, rel, &args) {
                    Ok(out) => ToolResult::ok(out),
                    Err(e) => ToolResult::err(format!("doc_create failed: {}", e)),
                }
            }
            ToolName::DocPatch => {
                let rel = args["path"].as_str().unwrap_or("");
                let full = match Self::resolve_workspace_path(workspace_root, rel, "doc_patch") {
                    Ok(p) => p,
                    Err(e) => return ToolResult::err(e),
                };
                self.snapshot_single(workspace_root, rel, "doc_patch");
                match ferrite_tools_doc::patch_document(&full, rel, &args) {
                    Ok(out) => ToolResult::ok(out),
                    Err(e) => ToolResult::err(format!("doc_patch failed: {}", e)),
                }
            }
            ToolName::PdfMerge => {
                let Some(arr) = args["inputs"].as_array() else {
                    return ToolResult::err("pdf_merge requires `inputs` array");
                };
                let mut resolved_inputs = Vec::new();
                for item in arr {
                    let rel = item.as_str().unwrap_or("");
                    match Self::resolve_workspace_path(workspace_root, rel, "pdf_merge") {
                        Ok(p) => resolved_inputs.push(p),
                        Err(e) => return ToolResult::err(e),
                    }
                }
                let out_rel = args["output"].as_str().unwrap_or("");
                let out_full =
                    match Self::resolve_workspace_path(workspace_root, out_rel, "pdf_merge") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                self.snapshot_single(workspace_root, out_rel, "pdf_merge");
                match ferrite_tools_doc::merge_pdfs(&resolved_inputs, &out_full, out_rel) {
                    Ok(msg) => ToolResult::ok(msg),
                    Err(e) => ToolResult::err(format!("pdf_merge failed: {}", e)),
                }
            }
            ToolName::PdfSplit => {
                let in_rel = args["input"].as_str().unwrap_or("");
                let out_rel = args["output"].as_str().unwrap_or("");
                let in_full =
                    match Self::resolve_workspace_path(workspace_root, in_rel, "pdf_split") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                let out_full =
                    match Self::resolve_workspace_path(workspace_root, out_rel, "pdf_split") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                let pages: Vec<u32> = args["pages"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_u64().map(|n| n as u32))
                            .collect()
                    })
                    .unwrap_or_default();
                self.snapshot_single(workspace_root, out_rel, "pdf_split");
                match ferrite_tools_doc::split_pdf(&in_full, &pages, &out_full, out_rel) {
                    Ok(msg) => ToolResult::ok(msg),
                    Err(e) => ToolResult::err(format!("pdf_split failed: {}", e)),
                }
            }

            // ── Image Engine ────────────────────────────────────────────────
            ToolName::ImageInspect => {
                let rel = args["path"].as_str().unwrap_or("");
                let full = match Self::resolve_workspace_path(workspace_root, rel, "image_inspect")
                {
                    Ok(p) => p,
                    Err(e) => return ToolResult::err(e),
                };
                match ferrite_tools_image::inspect_image(&full, rel) {
                    Ok(out) => ToolResult::ok(out),
                    Err(e) => ToolResult::err(format!("image_inspect failed: {}", e)),
                }
            }
            ToolName::ImageEdit => {
                let in_rel = args["input"].as_str().unwrap_or("");
                let out_rel = args["output"].as_str().unwrap_or(in_rel);
                let in_full =
                    match Self::resolve_workspace_path(workspace_root, in_rel, "image_edit") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                let out_full =
                    match Self::resolve_workspace_path(workspace_root, out_rel, "image_edit") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                let ops = args["ops"].as_array().cloned().unwrap_or_default();
                let quality = args["quality"].as_u64().map(|q| q as u8);
                self.snapshot_single(workspace_root, out_rel, "image_edit");
                match ferrite_tools_image::edit_image(&in_full, &out_full, out_rel, &ops, quality) {
                    Ok(msg) => ToolResult::ok(msg),
                    Err(e) => ToolResult::err(format!("image_edit failed: {}", e)),
                }
            }
            ToolName::ImageComposite => {
                let mode = args["mode"].as_str().unwrap_or("overlay").to_lowercase();
                let out_rel = args["output"].as_str().unwrap_or("");
                let out_full =
                    match Self::resolve_workspace_path(workspace_root, out_rel, "image_composite") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                self.snapshot_single(workspace_root, out_rel, "image_composite");
                if mode == "stitch" {
                    let Some(arr) = args["inputs"].as_array() else {
                        return ToolResult::err("image_composite stitch mode requires `inputs`");
                    };
                    let mut paths = Vec::new();
                    for item in arr {
                        let rel = item.as_str().unwrap_or("");
                        match Self::resolve_workspace_path(workspace_root, rel, "image_composite") {
                            Ok(p) => paths.push(p),
                            Err(e) => return ToolResult::err(e),
                        }
                    }
                    let direction = args["direction"].as_str().unwrap_or("horizontal");
                    let gap = args["gap"].as_u64().unwrap_or(0) as u32;
                    let color = args["color"].as_str().unwrap_or("#FFFFFF");
                    match ferrite_tools_image::stitch_images(
                        &paths, &out_full, out_rel, direction, gap, color,
                    ) {
                        Ok(msg) => ToolResult::ok(msg),
                        Err(e) => ToolResult::err(format!("image_composite stitch failed: {}", e)),
                    }
                } else {
                    let base_rel = args["base"].as_str().unwrap_or("");
                    let ov_rel = args["overlay"].as_str().unwrap_or("");
                    let base_full = match Self::resolve_workspace_path(
                        workspace_root,
                        base_rel,
                        "image_composite",
                    ) {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                    let ov_full = match Self::resolve_workspace_path(
                        workspace_root,
                        ov_rel,
                        "image_composite",
                    ) {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                    match ferrite_tools_image::overlay_image(
                        &base_full, &ov_full, &out_full, out_rel, &args,
                    ) {
                        Ok(msg) => ToolResult::ok(msg),
                        Err(e) => ToolResult::err(format!("image_composite overlay failed: {}", e)),
                    }
                }
            }
            ToolName::ImageAnnotate => {
                let in_rel = args["input"].as_str().unwrap_or("");
                let out_rel = args["output"].as_str().unwrap_or(in_rel);
                let in_full =
                    match Self::resolve_workspace_path(workspace_root, in_rel, "image_annotate") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                let out_full =
                    match Self::resolve_workspace_path(workspace_root, out_rel, "image_annotate") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                let anns = args["annotations"].as_array().cloned().unwrap_or_default();
                self.snapshot_single(workspace_root, out_rel, "image_annotate");
                match ferrite_tools_image::annotate_image(&in_full, &out_full, out_rel, &anns) {
                    Ok(msg) => ToolResult::ok(msg),
                    Err(e) => ToolResult::err(format!("image_annotate failed: {}", e)),
                }
            }
            ToolName::ImageBatch => {
                let in_rel = args["input_dir"].as_str().unwrap_or(".");
                let out_rel = args["output_dir"].as_str().unwrap_or("out");
                let in_full =
                    match Self::resolve_workspace_path(workspace_root, in_rel, "image_batch") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                let out_full =
                    match Self::resolve_workspace_path(workspace_root, out_rel, "image_batch") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                let ops = args["ops"].as_array().cloned().unwrap_or_default();
                let fmt = args["format"].as_str();
                let quality = args["quality"].as_u64().map(|q| q as u8);
                match ferrite_tools_image::batch_edit_images(&in_full, &out_full, &ops, fmt, quality)
                {
                    Ok(msg) => ToolResult::ok(msg),
                    Err(e) => ToolResult::err(format!("image_batch failed: {}", e)),
                }
            }
            ToolName::SvgToPng => {
                let out_rel = args["output"].as_str().unwrap_or("");
                let out_full =
                    match Self::resolve_workspace_path(workspace_root, out_rel, "svg_to_png") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                let svg_text = if let Some(inline) = args["svg"].as_str() {
                    inline.to_string()
                } else if let Some(svg_rel) = args["svg_path"].as_str() {
                    let svg_full = match Self::resolve_workspace_path(
                        workspace_root,
                        svg_rel,
                        "svg_to_png",
                    ) {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                    match std::fs::read_to_string(&svg_full) {
                        Ok(s) => s,
                        Err(e) => return ToolResult::err(format!("Failed to read SVG: {}", e)),
                    }
                } else {
                    return ToolResult::err("svg_to_png requires either `svg` or `svg_path`");
                };
                let scale = args["scale"].as_f64().unwrap_or(2.0) as f32;
                let bg = args["background"].as_str();
                self.snapshot_single(workspace_root, out_rel, "svg_to_png");
                match ferrite_tools_image::svg_to_png(&svg_text, &out_full, out_rel, scale, bg) {
                    Ok(msg) => ToolResult::ok(msg),
                    Err(e) => ToolResult::err(format!("svg_to_png failed: {}", e)),
                }
            }
            ToolName::ImageUnderstand => {
                let rel = args["path"].as_str().unwrap_or("");
                let question = args["question"]
                    .as_str()
                    .unwrap_or("Describe this image concisely.");
                let full =
                    match Self::resolve_workspace_path(workspace_root, rel, "image_understand") {
                        Ok(p) => p,
                        Err(e) => return ToolResult::err(e),
                    };
                let crop = args.get("crop").and_then(|c| {
                    Some((
                        c["x"].as_u64()? as u32,
                        c["y"].as_u64()? as u32,
                        c["width"].as_u64()? as u32,
                        c["height"].as_u64()? as u32,
                    ))
                });
                let opts = ferrite_tools_image::VisionRequestOptions {
                    ollama_endpoint: self.ollama_endpoint.clone(),
                    vision_model: self.vision_model.clone(),
                    detail: args["detail"].as_str().unwrap_or("low").to_string(),
                    crop,
                };
                match ferrite_tools_image::understand_image_via_ollama(&full, question, &opts).await
                {
                    Ok(ans) => ToolResult::ok(ans),
                    Err(e) => ToolResult::err(format!("image_understand failed: {}", e)),
                }
            }
        }
    }
}
