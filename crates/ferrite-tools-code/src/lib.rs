use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use tree_sitter::{Language, Node, Parser};

/// Maximum symbols emitted by `outline_file` to guarantee low token usage.
pub const OUTLINE_MAX_SYMBOLS: usize = 200;
/// Maximum bytes emitted by `build_repo_map`.
pub const REPO_MAP_DEFAULT_MAX_BYTES: usize = 6 * 1024;
/// Default max files scanned by `build_repo_map`.
pub const REPO_MAP_DEFAULT_MAX_FILES: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolEntry {
    pub kind: String,
    pub name: String,
    pub start_line: usize,
    pub end_line: usize,
    pub depth: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileOutline {
    pub path: String,
    pub language: String,
    pub total_lines: usize,
    pub symbols: Vec<SymbolEntry>,
    pub truncated: bool,
}

impl FileOutline {
    /// Render a compact, token-efficient outline string.
    pub fn format_compact(&self) -> String {
        let mut out = format!(
            "# Outline: {} ({}, {} lines)\n",
            self.path, self.language, self.total_lines
        );
        if self.symbols.is_empty() {
            out.push_str("(no top-level symbols detected)\n");
            return out;
        }
        for sym in &self.symbols {
            let indent = "  ".repeat(sym.depth);
            out.push_str(&format!(
                "{}{} {} (L{}-L{})\n",
                indent, sym.kind, sym.name, sym.start_line, sym.end_line
            ));
        }
        if self.truncated {
            out.push_str(&format!(
                "... [truncated at {} symbols; use read_file with line ranges for detail]\n",
                OUTLINE_MAX_SYMBOLS
            ));
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SupportedLang {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Markdown,
    Toml,
}

impl SupportedLang {
    fn detect(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "js" | "jsx" | "mjs" | "cjs" => Some(Self::JavaScript),
            "py" => Some(Self::Python),
            "md" | "markdown" => Some(Self::Markdown),
            "toml" => Some(Self::Toml),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Markdown => "markdown",
            Self::Toml => "toml",
        }
    }

    fn ts_language(self) -> Option<Language> {
        match self {
            Self::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
            Self::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
            Self::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
            Self::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
            Self::Python => Some(tree_sitter_python::LANGUAGE.into()),
            Self::Markdown | Self::Toml => None,
        }
    }
}

/// Parse a source file and extract its structural symbol outline.
pub fn outline_file(full_path: &Path, display_path: &str) -> Result<FileOutline> {
    let source = fs::read_to_string(full_path)
        .with_context(|| format!("Failed to read '{}' for outline", display_path))?;
    let total_lines = source.lines().count();

    let Some(lang) = SupportedLang::detect(full_path) else {
        return Ok(FileOutline {
            path: display_path.to_string(),
            language: "text".to_string(),
            total_lines,
            symbols: Vec::new(),
            truncated: false,
        });
    };

    let mut symbols = Vec::new();
    let mut truncated = false;

    match lang {
        SupportedLang::Markdown => {
            outline_markdown(&source, &mut symbols, &mut truncated);
        }
        SupportedLang::Toml => {
            outline_toml(&source, &mut symbols, &mut truncated);
        }
        _ => {
            if let Some(ts_lang) = lang.ts_language() {
                let mut parser = Parser::new();
                parser
                    .set_language(&ts_lang)
                    .context("Failed to initialize tree-sitter grammar")?;
                if let Some(tree) = parser.parse(&source, None) {
                    collect_ts_symbols(
                        tree.root_node(),
                        source.as_bytes(),
                        lang,
                        0,
                        &mut symbols,
                        &mut truncated,
                    );
                }
            }
        }
    }

    Ok(FileOutline {
        path: display_path.to_string(),
        language: lang.name().to_string(),
        total_lines,
        symbols,
        truncated,
    })
}

fn outline_markdown(source: &str, out: &mut Vec<SymbolEntry>, truncated: &mut bool) {
    let mut in_fence = false;
    for (idx, line) in source.lines().enumerate() {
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
                let title = trimmed[level..].trim();
                if !title.is_empty() {
                    if out.len() >= OUTLINE_MAX_SYMBOLS {
                        *truncated = true;
                        return;
                    }
                    out.push(SymbolEntry {
                        kind: format!("h{}", level),
                        name: title.to_string(),
                        start_line: idx + 1,
                        end_line: idx + 1,
                        depth: level.saturating_sub(1),
                    });
                }
            }
        }
    }
}

fn outline_toml(source: &str, out: &mut Vec<SymbolEntry>, truncated: &mut bool) {
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if out.len() >= OUTLINE_MAX_SYMBOLS {
                *truncated = true;
                return;
            }
            out.push(SymbolEntry {
                kind: "section".to_string(),
                name: trimmed.to_string(),
                start_line: idx + 1,
                end_line: idx + 1,
                depth: 0,
            });
        }
    }
}

fn collect_ts_symbols(
    node: Node,
    src: &[u8],
    lang: SupportedLang,
    depth: usize,
    out: &mut Vec<SymbolEntry>,
    truncated: &mut bool,
) {
    if out.len() >= OUTLINE_MAX_SYMBOLS {
        *truncated = true;
        return;
    }

    let kind = node.kind();
    let mut next_depth = depth;

    if let Some((sym_kind, sym_name)) = extract_symbol_info(node, src, lang, kind) {
        out.push(SymbolEntry {
            kind: sym_kind.to_string(),
            name: sym_name,
            start_line: node.start_position().row + 1,
            end_line: node.end_position().row + 1,
            depth,
        });
        next_depth = depth + 1;
    }

    // Only recurse into container nodes so we don't explode into function body locals.
    let should_recurse = match lang {
        SupportedLang::Rust => matches!(
            kind,
            "source_file" | "mod_item" | "declaration_list" | "impl_item" | "trait_item"
        ),
        SupportedLang::TypeScript | SupportedLang::Tsx | SupportedLang::JavaScript => matches!(
            kind,
            "program"
                | "export_statement"
                | "class_declaration"
                | "abstract_class_declaration"
                | "class_body"
                | "interface_declaration"
                | "internal_module"
                | "module"
                | "statement_block"
        ),
        SupportedLang::Python => matches!(kind, "module" | "class_definition" | "block" | "decorated_definition"),
        SupportedLang::Markdown | SupportedLang::Toml => false,
    };

    if should_recurse {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if out.len() >= OUTLINE_MAX_SYMBOLS {
                *truncated = true;
                break;
            }
            collect_ts_symbols(child, src, lang, next_depth, out, truncated);
        }
    }
}

fn node_text(node: Node, src: &[u8]) -> String {
    node.utf8_text(src)
        .unwrap_or("")
        .trim()
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn child_text_by_field(node: Node, field: &str, src: &[u8]) -> Option<String> {
    node.child_by_field_name(field)
        .map(|n| node_text(n, src))
        .filter(|s| !s.is_empty())
}

fn extract_symbol_info(
    node: Node,
    src: &[u8],
    lang: SupportedLang,
    kind: &str,
) -> Option<(&'static str, String)> {
    match lang {
        SupportedLang::Rust => match kind {
            "function_item" | "function_signature_item" => {
                Some(("fn", child_text_by_field(node, "name", src)?))
            }
            "struct_item" => Some(("struct", child_text_by_field(node, "name", src)?)),
            "enum_item" => Some(("enum", child_text_by_field(node, "name", src)?)),
            "trait_item" => Some(("trait", child_text_by_field(node, "name", src)?)),
            "type_item" => Some(("type", child_text_by_field(node, "name", src)?)),
            "mod_item" => Some(("mod", child_text_by_field(node, "name", src)?)),
            "const_item" => Some(("const", child_text_by_field(node, "name", src)?)),
            "impl_item" => {
                let target = child_text_by_field(node, "type", src)?;
                if let Some(tr) = child_text_by_field(node, "trait", src) {
                    Some(("impl", format!("{} for {}", tr, target)))
                } else {
                    Some(("impl", target))
                }
            }
            _ => None,
        },
        SupportedLang::TypeScript | SupportedLang::Tsx | SupportedLang::JavaScript => match kind {
            "function_declaration" | "generator_function_declaration" => {
                Some(("fn", child_text_by_field(node, "name", src)?))
            }
            "method_definition" => Some(("method", child_text_by_field(node, "name", src)?)),
            "class_declaration" | "abstract_class_declaration" => {
                Some(("class", child_text_by_field(node, "name", src)?))
            }
            "interface_declaration" => {
                Some(("interface", child_text_by_field(node, "name", src)?))
            }
            "type_alias_declaration" => Some(("type", child_text_by_field(node, "name", src)?)),
            "enum_declaration" => Some(("enum", child_text_by_field(node, "name", src)?)),
            _ => None,
        },
        SupportedLang::Python => match kind {
            "function_definition" => Some(("def", child_text_by_field(node, "name", src)?)),
            "class_definition" => Some(("class", child_text_by_field(node, "name", src)?)),
            _ => None,
        },
        SupportedLang::Markdown | SupportedLang::Toml => None,
    }
}

/// Build a compact `.gitignore`-respecting architectural map of a workspace,
/// listing top-level symbols per source file while strictly honoring a byte budget.
pub fn build_repo_map(
    workspace_root: &Path,
    max_files: usize,
    max_bytes: usize,
) -> Result<String> {
    let file_limit = max_files.clamp(1, 200);
    let byte_limit = max_bytes.clamp(512, 32 * 1024);

    let mut files = Vec::new();
    let walker = WalkBuilder::new(workspace_root)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .build();

    for entry in walker.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if SupportedLang::detect(path).is_none() {
            continue;
        }
        if let Ok(rel) = path.strip_prefix(workspace_root) {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if rel_str.starts_with("target/") || rel_str.starts_with("node_modules/") {
                continue;
            }
            files.push((rel_str, path.to_path_buf()));
        }
    }

    files.sort_by(|a, b| a.0.cmp(&b.0));

    let total_files = files.len();
    let mut out = format!("# Repo Map ({} source files detected)\n", total_files);
    let mut included = 0usize;
    let mut truncated = false;

    for (rel, full_path) in files.iter().take(file_limit) {
        let line = match outline_file(full_path, rel) {
            Ok(outline) => {
                let top_syms: Vec<String> = outline
                    .symbols
                    .iter()
                    .filter(|s| s.depth == 0)
                    .take(10)
                    .map(|s| format!("{} {}", s.kind, s.name))
                    .collect();
                if top_syms.is_empty() {
                    format!("- {} ({}L)\n", rel, outline.total_lines)
                } else {
                    format!(
                        "- {} ({}L): {}\n",
                        rel,
                        outline.total_lines,
                        top_syms.join(", ")
                    )
                }
            }
            Err(_) => format!("- {}\n", rel),
        };

        if out.len() + line.len() > byte_limit {
            truncated = true;
            break;
        }
        out.push_str(&line);
        included += 1;
    }

    if included < total_files || truncated {
        out.push_str(&format!(
            "... [showing {} of {} source files; call `code_outline` on specific files for full symbol lines]\n",
            included, total_files
        ));
    }

    Ok(out)
}
