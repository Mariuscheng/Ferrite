pub mod markdown;
pub mod ooxml;
pub mod pdf;
pub mod spreadsheet;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

/// Hard byte cap for document text returned to the LLM.
pub const DOC_READ_MAX_BYTES: usize = 12 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocFormat {
    Markdown,
    Docx,
    Xlsx,
    Pptx,
    Pdf,
    Csv,
}

impl DocFormat {
    pub fn detect(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_lowercase();
        match ext.as_str() {
            "md" | "markdown" => Some(Self::Markdown),
            "docx" => Some(Self::Docx),
            "xlsx" | "xls" | "ods" => Some(Self::Xlsx),
            "pptx" => Some(Self::Pptx),
            "pdf" => Some(Self::Pdf),
            "csv" => Some(Self::Csv),
            _ => None,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_lowercase().as_str() {
            "md" | "markdown" => Some(Self::Markdown),
            "docx" => Some(Self::Docx),
            "xlsx" => Some(Self::Xlsx),
            "pptx" => Some(Self::Pptx),
            "pdf" => Some(Self::Pdf),
            "csv" => Some(Self::Csv),
            _ => None,
        }
    }
}

/// Truncate UTF-8 text to `max_bytes` on a safe character boundary.
pub(crate) fn clip_utf8_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let omitted = text.len().saturating_sub(end);
    (
        format!(
            "{}\n\n... [truncated {} bytes; specify a narrower section/page/range to read more]",
            &text[..end],
            omitted
        ),
        true,
    )
}

/// Progressive disclosure step 1: inspect any supported document's structure
/// (TOC, headings, sheets, slide titles, or PDF page count) without dumping full text.
pub fn inspect_document(path: &Path, display_path: &str) -> Result<String> {
    let format = DocFormat::detect(path)
        .with_context(|| format!("Unsupported document extension for '{}'", display_path))?;

    let raw = match format {
        DocFormat::Markdown => markdown::inspect_markdown(path, display_path)?,
        DocFormat::Docx => ooxml::inspect_docx(path, display_path)?,
        DocFormat::Pptx => ooxml::inspect_pptx(path, display_path)?,
        DocFormat::Xlsx => spreadsheet::inspect_xlsx(path, display_path)?,
        DocFormat::Csv => spreadsheet::inspect_csv(path, display_path)?,
        DocFormat::Pdf => pdf::inspect_pdf(path, display_path)?,
    };

    Ok(clip_utf8_bytes(&raw, DOC_READ_MAX_BYTES).0)
}

/// Progressive disclosure step 2: read only a targeted section, slide range,
/// sheet range, or page range from a document.
pub fn read_document(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let format = DocFormat::detect(path)
        .with_context(|| format!("Unsupported document extension for '{}'", display_path))?;

    let raw = match format {
        DocFormat::Markdown => markdown::read_markdown_section(path, display_path, args)?,
        DocFormat::Docx => ooxml::read_docx(path, display_path, args)?,
        DocFormat::Pptx => ooxml::read_pptx(path, display_path, args)?,
        DocFormat::Xlsx => spreadsheet::read_xlsx(path, display_path, args)?,
        DocFormat::Csv => spreadsheet::read_csv(path, display_path, args)?,
        DocFormat::Pdf => pdf::read_pdf(path, display_path, args)?,
    };

    Ok(clip_utf8_bytes(&raw, DOC_READ_MAX_BYTES).0)
}

/// Create a new structured document (Markdown, DOCX, XLSX, PPTX, PDF, CSV).
pub fn create_document(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create parent dir for '{}'", display_path))?;
    }

    let format = args["format"]
        .as_str()
        .and_then(DocFormat::from_name)
        .or_else(|| DocFormat::detect(path))
        .with_context(|| format!("Could not determine document format for '{}'", display_path))?;

    match format {
        DocFormat::Markdown => markdown::create_markdown(path, display_path, args),
        DocFormat::Docx => ooxml::create_docx(path, display_path, args),
        DocFormat::Pptx => ooxml::create_pptx(path, display_path, args),
        DocFormat::Xlsx => spreadsheet::create_xlsx(path, display_path, args),
        DocFormat::Csv => spreadsheet::create_csv(path, display_path, args),
        DocFormat::Pdf => pdf::create_pdf(path, display_path, args),
    }
}

/// Surgically patch an existing document without rewriting unrelated sections or XML.
pub fn patch_document(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let format = DocFormat::detect(path)
        .with_context(|| format!("Unsupported document extension for '{}'", display_path))?;

    match format {
        DocFormat::Markdown => markdown::patch_markdown_section(path, display_path, args),
        DocFormat::Docx => ooxml::patch_docx(path, display_path, args),
        DocFormat::Pptx => ooxml::patch_pptx(path, display_path, args),
        DocFormat::Xlsx => spreadsheet::patch_xlsx(path, display_path, args),
        DocFormat::Csv => spreadsheet::patch_csv(path, display_path, args),
        DocFormat::Pdf => anyhow::bail!(
            "Direct in-place text patching of binary PDF is not supported; use pdf_merge/pdf_split or regenerate from Markdown/DOCX."
        ),
    }
}

/// Deterministic local PDF merge (0 LLM output tokens).
pub fn merge_pdfs(inputs: &[PathBuf], output: &Path, display_output: &str) -> Result<String> {
    pdf::merge_pdfs(inputs, output, display_output)
}

/// Deterministic local PDF page extraction / split (0 LLM output tokens).
pub fn split_pdf(
    input: &Path,
    pages: &[u32],
    output: &Path,
    display_output: &str,
) -> Result<String> {
    pdf::split_pdf(input, pages, output, display_output)
}
