use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use serde_json::Value;

pub fn inspect_pdf(path: &Path, display_path: &str) -> Result<String> {
    let doc =
        Document::load(path).with_context(|| format!("Failed to load PDF '{}'", display_path))?;
    let pages = doc.get_pages();
    let total_pages = pages.len();

    let mut out = format!(
        "# PDF Inspect: {} (PDF {}, {} page(s))\n",
        display_path, doc.version, total_pages
    );

    if let Ok(Object::Reference(info_id)) = doc.trailer.get(b"Info") {
        if let Ok(Object::Dictionary(dict)) = doc.get_object(*info_id) {
            for key in [b"Title".as_slice(), b"Author".as_slice(), b"Subject".as_slice()] {
                if let Ok(Object::String(bytes, _)) = dict.get(key) {
                    let val = String::from_utf8_lossy(bytes);
                    if !val.trim().is_empty() {
                        out.push_str(&format!(
                            "- {}: {}\n",
                            String::from_utf8_lossy(key),
                            val.trim()
                        ));
                    }
                }
            }
        }
    }

    out.push_str("## Page Previews (first 5 pages)\n");
    for page_num in pages.keys().take(5) {
        let snippet = doc
            .extract_text(&[*page_num])
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|l| l.chars().take(100).collect::<String>())
            .unwrap_or_else(|| "(no extractable text — may be scanned image)".to_string());
        out.push_str(&format!("- Page {}: {}\n", page_num, snippet));
    }

    Ok(out)
}

pub fn read_pdf(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let doc =
        Document::load(path).with_context(|| format!("Failed to load PDF '{}'", display_path))?;
    let pages = doc.get_pages();
    let total_pages = pages.len() as u32;

    let start_page = args["start_page"].as_u64().unwrap_or(1).max(1) as u32;
    let end_page = args["end_page"]
        .as_u64()
        .map(|v| v as u32)
        .unwrap_or((start_page + 9).min(total_pages))
        .min(total_pages);

    let mut out = format!(
        "# PDF Text: {} (pages {}-{} of {})\n\n",
        display_path, start_page, end_page, total_pages
    );

    for page_num in start_page..=end_page {
        let text = doc.extract_text(&[page_num]).unwrap_or_default();
        out.push_str(&format!("## Page {}\n", page_num));
        if text.trim().is_empty() {
            out.push_str("(no extractable text on this page; if scanned, render/inspect via local Ollama VLM)\n\n");
        } else {
            out.push_str(text.trim());
            out.push_str("\n\n");
        }
    }

    Ok(out)
}

/// Create a clean multi-page PDF document from lines of text using `lopdf`.
pub fn create_pdf(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let title = args["title"].as_str().unwrap_or("");
    let body = args["content"]
        .as_str()
        .or_else(|| args["text"].as_str())
        .unwrap_or("");

    let mut all_lines: Vec<String> = Vec::new();
    if !title.is_empty() {
        all_lines.push(title.to_string());
        all_lines.push(String::new());
    }
    for line in body.lines() {
        all_lines.push(line.to_string());
    }
    if all_lines.is_empty() {
        all_lines.push("(empty document)".to_string());
    }

    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => font_id,
        },
    });

    let lines_per_page = 45usize;
    let mut page_ids: Vec<Object> = Vec::new();

    for chunk in all_lines.chunks(lines_per_page) {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 11.into()]),
            Operation::new("TL", vec![15.into()]),
            Operation::new("Td", vec![50.into(), 780.into()]),
        ];

        for (i, line) in chunk.iter().enumerate() {
            if i > 0 {
                ops.push(Operation::new("T*", vec![]));
            }
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(line.as_str())],
            ));
        }
        ops.push(Operation::new("ET", vec![]));

        let content_bytes = Content { operations: ops }.encode()?;
        let content_id = doc.add_object(Stream::new(dictionary! {}, content_bytes));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
            "Resources" => resources_id,
        });
        page_ids.push(page_id.into());
    }

    let page_count = page_ids.len();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids,
            "Count" => page_count as i64,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    if !title.is_empty() {
        let info_id = doc.add_object(dictionary! {
            "Title" => Object::string_literal(title),
            "Producer" => Object::string_literal("Ferrite v2 Document Engine"),
        });
        doc.trailer.set("Info", info_id);
    }

    doc.compress();
    doc.save(path)
        .with_context(|| format!("Failed to save PDF '{}'", display_path))?;

    Ok(format!(
        "Created PDF '{}' ({} page(s))",
        display_path, page_count
    ))
}

/// Merge multiple PDF files into one output PDF locally (0 LLM tokens).
pub fn merge_pdfs(inputs: &[PathBuf], output: &Path, display_output: &str) -> Result<String> {
    if inputs.len() < 2 {
        anyhow::bail!("pdf_merge requires at least 2 input PDF files");
    }

    let mut max_id = 1u32;
    let mut documents_pages: BTreeMap<ObjectId, Object> = BTreeMap::new();
    let mut documents_objects: BTreeMap<ObjectId, Object> = BTreeMap::new();
    let mut merged = Document::with_version("1.5");

    for input_path in inputs {
        let mut doc = Document::load(input_path)
            .with_context(|| format!("Failed to load input PDF {:?}", input_path))?;
        doc.renumber_objects_with(max_id);
        max_id = doc.max_id + 1;

        for (_, object_id) in doc.get_pages() {
            if let Ok(obj) = doc.get_object(object_id) {
                documents_pages.insert(object_id, obj.clone());
            }
        }
        documents_objects.extend(doc.objects);
    }

    let mut catalog_object: Option<(ObjectId, Object)> = None;
    let mut pages_object: Option<(ObjectId, Object)> = None;

    for (object_id, object) in documents_objects {
        match object.type_name().unwrap_or("") {
            "Catalog" => {
                catalog_object = Some((
                    catalog_object.as_ref().map(|(id, _)| *id).unwrap_or(object_id),
                    object,
                ));
            }
            "Pages" => {
                if let Ok(dictionary) = object.as_dict() {
                    let mut dictionary = dictionary.clone();
                    if let Some((_, ref existing)) = pages_object {
                        if let Ok(old_dict) = existing.as_dict() {
                            dictionary.extend(old_dict);
                        }
                    }
                    pages_object = Some((
                        pages_object.as_ref().map(|(id, _)| *id).unwrap_or(object_id),
                        Object::Dictionary(dictionary),
                    ));
                }
            }
            "Page" | "Outlines" | "Outline" => {}
            _ => {
                merged.objects.insert(object_id, object);
            }
        }
    }

    let (pages_id, pages_obj) = pages_object.context("Merged PDFs contain no Pages root")?;
    let (catalog_id, catalog_obj) =
        catalog_object.context("Merged PDFs contain no Catalog root")?;

    for (object_id, mut object) in documents_pages.clone() {
        if let Ok(dict) = object.as_dict_mut() {
            dict.set("Parent", pages_id);
        }
        merged.objects.insert(object_id, object);
    }

    let total_pages = documents_pages.len();
    if let Ok(mut pages_dict) = pages_obj.as_dict().cloned() {
        pages_dict.set("Count", total_pages as u32);
        pages_dict.set(
            "Kids",
            documents_pages
                .keys()
                .map(|&id| Object::Reference(id))
                .collect::<Vec<_>>(),
        );
        merged.objects.insert(pages_id, Object::Dictionary(pages_dict));
    }

    if let Ok(mut catalog_dict) = catalog_obj.as_dict().cloned() {
        catalog_dict.set("Pages", pages_id);
        catalog_dict.remove(b"Outlines");
        merged
            .objects
            .insert(catalog_id, Object::Dictionary(catalog_dict));
    }

    merged.trailer.set("Root", catalog_id);
    merged.max_id = merged.objects.len() as u32;
    merged.renumber_objects();
    merged.adjust_zero_pages();
    merged.compress();

    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    merged
        .save(output)
        .with_context(|| format!("Failed to save merged PDF '{}'", display_output))?;

    Ok(format!(
        "Merged {} PDFs into '{}' ({} total pages)",
        inputs.len(),
        display_output,
        total_pages
    ))
}

/// Extract selected 1-based page numbers from a PDF into a new PDF locally.
pub fn split_pdf(
    input: &Path,
    keep_pages: &[u32],
    output: &Path,
    display_output: &str,
) -> Result<String> {
    if keep_pages.is_empty() {
        anyhow::bail!("pdf_split requires at least one 1-based page number");
    }

    let mut doc =
        Document::load(input).with_context(|| format!("Failed to load PDF {:?}", input))?;
    let all_pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    let delete_pages: Vec<u32> = all_pages
        .into_iter()
        .filter(|p| !keep_pages.contains(p))
        .collect();

    if delete_pages.len() == doc.get_pages().len() {
        anyhow::bail!("None of the requested pages exist in the PDF");
    }

    doc.delete_pages(&delete_pages);
    doc.prune_objects();
    doc.renumber_objects();

    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    doc.save(output)
        .with_context(|| format!("Failed to save split PDF '{}'", display_output))?;

    Ok(format!(
        "Extracted {} page(s) into '{}'",
        doc.get_pages().len(),
        display_output
    ))
}
