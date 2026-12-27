use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;
use serde_json::Value;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

// ===========================================================================
// DOCX (Word) — Structural Inspect, Read, Create & Style-Preserving Patch
// ===========================================================================

#[derive(Debug, Clone)]
struct DocxParagraph {
    index: usize,
    style: Option<String>,
    text: String,
}

fn parse_docx_paragraphs(xml: &str) -> (Vec<DocxParagraph>, usize) {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut paragraphs = Vec::new();
    let mut table_count = 0usize;
    let mut in_p = false;
    let mut in_t = false;
    let mut current_style: Option<String> = None;
    let mut current_text = String::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                b"w:p" => {
                    in_p = true;
                    current_style = None;
                    current_text.clear();
                }
                b"w:t" if in_p => {
                    in_t = true;
                }
                b"w:tbl" => {
                    table_count += 1;
                }
                b"w:pStyle" if in_p => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"w:val" {
                            current_style =
                                Some(String::from_utf8_lossy(&attr.value).to_string());
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => match e.name().as_ref() {
                b"w:pStyle" if in_p => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"w:val" {
                            current_style =
                                Some(String::from_utf8_lossy(&attr.value).to_string());
                        }
                    }
                }
                b"w:br" if in_p => current_text.push('\n'),
                b"w:tab" if in_p => current_text.push('\t'),
                _ => {}
            },
            Ok(Event::Text(ref e)) if in_p && in_t => {
                if let Ok(unescaped) = e.unescape() {
                    current_text.push_str(&unescaped);
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                b"w:t" => in_t = false,
                b"w:p" if in_p => {
                    let trimmed = current_text.trim().to_string();
                    if !trimmed.is_empty() {
                        paragraphs.push(DocxParagraph {
                            index: paragraphs.len() + 1,
                            style: current_style.take(),
                            text: trimmed,
                        });
                    }
                    in_p = false;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    (paragraphs, table_count)
}

fn read_zip_entry_string(archive: &mut ZipArchive<File>, entry_name: &str) -> Result<String> {
    let mut entry = archive
        .by_name(entry_name)
        .with_context(|| format!("Missing '{}' in OOXML archive", entry_name))?;
    let mut xml = String::new();
    entry.read_to_string(&mut xml)?;
    Ok(xml)
}

pub fn inspect_docx(path: &Path, display_path: &str) -> Result<String> {
    let file = File::open(path).with_context(|| format!("Failed to open '{}'", display_path))?;
    let mut archive = ZipArchive::new(file).context("Invalid DOCX zip archive")?;
    let xml = read_zip_entry_string(&mut archive, "word/document.xml")?;
    let (paragraphs, table_count) = parse_docx_paragraphs(&xml);

    let mut out = format!(
        "# DOCX Inspect: {} ({} non-empty paragraphs, {} tables)\n",
        display_path,
        paragraphs.len(),
        table_count
    );

    let headings: Vec<&DocxParagraph> = paragraphs
        .iter()
        .filter(|p| {
            p.style
                .as_deref()
                .map(|s| s.to_lowercase().contains("heading") || s.to_lowercase().contains("title"))
                .unwrap_or(false)
        })
        .collect();

    if !headings.is_empty() {
        out.push_str("## Headings\n");
        for h in headings {
            out.push_str(&format!(
                "- [P{}] ({}) {}\n",
                h.index,
                h.style.as_deref().unwrap_or("Heading"),
                h.text
            ));
        }
    }

    out.push_str("## Preview (first 5 paragraphs)\n");
    for p in paragraphs.iter().take(5) {
        let preview: String = p.text.chars().take(120).collect();
        out.push_str(&format!("- [P{}] {}\n", p.index, preview));
    }

    Ok(out)
}

pub fn read_docx(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let file = File::open(path).with_context(|| format!("Failed to open '{}'", display_path))?;
    let mut archive = ZipArchive::new(file).context("Invalid DOCX zip archive")?;
    let xml = read_zip_entry_string(&mut archive, "word/document.xml")?;
    let (paragraphs, _) = parse_docx_paragraphs(&xml);

    let start_para = args["start_para"].as_u64().unwrap_or(1).max(1) as usize;
    let end_para = args["end_para"]
        .as_u64()
        .map(|v| v as usize)
        .unwrap_or(start_para + 79)
        .min(paragraphs.len());

    let mut out = format!(
        "# DOCX Content: {} (paragraphs {}-{} of {})\n\n",
        display_path,
        start_para.min(paragraphs.len()),
        end_para,
        paragraphs.len()
    );

    for p in paragraphs
        .iter()
        .filter(|p| p.index >= start_para && p.index <= end_para)
    {
        let prefix = match p.style.as_deref() {
            Some(s) if s.eq_ignore_ascii_case("Heading1") || s.eq_ignore_ascii_case("Title") => {
                "# "
            }
            Some(s) if s.eq_ignore_ascii_case("Heading2") => "## ",
            Some(s) if s.eq_ignore_ascii_case("Heading3") => "### ",
            _ => "",
        };
        out.push_str(&format!("[P{}] {}{}\n\n", p.index, prefix, p.text));
    }

    Ok(out)
}

/// Create a clean, valid Microsoft Word `.docx` document from structured blocks
/// or Markdown-like lines (`# H1`, `## H2`, `- bullet`, plain paragraphs).
pub fn create_docx(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let mut body_xml = String::new();

    if let Some(title) = args["title"].as_str().filter(|s| !s.is_empty()) {
        body_xml.push_str(&docx_paragraph_xml(Some("Title"), title));
    }

    if let Some(paragraphs) = args["paragraphs"].as_array() {
        for item in paragraphs {
            if let Some(text) = item.as_str() {
                body_xml.push_str(&markdown_line_to_docx_xml(text));
            } else if let Some(obj) = item.as_object() {
                let text = obj.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let style = obj.get("style").and_then(|v| v.as_str());
                body_xml.push_str(&docx_paragraph_xml(style, text));
            }
        }
    } else if let Some(content) = args["content"].as_str().or_else(|| args["markdown"].as_str()) {
        for line in content.lines() {
            if !line.trim().is_empty() {
                body_xml.push_str(&markdown_line_to_docx_xml(line));
            }
        }
    }

    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    {body_xml}
    <w:sectPr/>
  </w:body>
</w:document>"#
    );

    let file = File::create(path).with_context(|| format!("Failed to create '{}'", display_path))?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", opts)?;
    zip.write_all(DOCX_CONTENT_TYPES.as_bytes())?;

    zip.start_file("_rels/.rels", opts)?;
    zip.write_all(DOCX_RELS.as_bytes())?;

    zip.start_file("word/_rels/document.xml.rels", opts)?;
    zip.write_all(DOCX_DOC_RELS.as_bytes())?;

    zip.start_file("word/styles.xml", opts)?;
    zip.write_all(DOCX_STYLES.as_bytes())?;

    zip.start_file("word/document.xml", opts)?;
    zip.write_all(document_xml.as_bytes())?;

    zip.finish()?;
    Ok(format!("Created DOCX '{}'", display_path))
}

fn markdown_line_to_docx_xml(line: &str) -> String {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("### ") {
        docx_paragraph_xml(Some("Heading3"), rest)
    } else if let Some(rest) = trimmed.strip_prefix("## ") {
        docx_paragraph_xml(Some("Heading2"), rest)
    } else if let Some(rest) = trimmed.strip_prefix("# ") {
        docx_paragraph_xml(Some("Heading1"), rest)
    } else if let Some(rest) = trimmed.strip_prefix("- ") {
        docx_paragraph_xml(None, &format!("• {}", rest))
    } else {
        docx_paragraph_xml(None, trimmed)
    }
}

fn docx_paragraph_xml(style: Option<&str>, text: &str) -> String {
    let style_xml = match style {
        Some(s) => format!(r#"<w:pPr><w:pStyle w:val="{}"/></w:pPr>"#, xml_escape(s)),
        None => String::new(),
    };
    format!(
        r#"<w:p>{}<w:r><w:t xml:space="preserve">{}</w:t></w:r></w:p>"#,
        style_xml,
        xml_escape(text)
    )
}

/// Surgically replace text inside `word/document.xml` while preserving all
/// remaining ZIP entries (styles, media, headers, footers, numbering).
pub fn patch_docx(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let search = args["search"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("patch docx requires non-empty `search` text")?;
    let replace = args["replace"]
        .as_str()
        .context("patch docx requires `replace` text")?;

    let count = patch_ooxml_entries(path, &["word/document.xml"], search, replace)?;
    if count == 0 {
        anyhow::bail!(
            "Search text '{}' not found in '{}'",
            search,
            display_path
        );
    }
    Ok(format!(
        "Patched DOCX '{}': replaced {} occurrence(s) while preserving original styles",
        display_path, count
    ))
}

// ===========================================================================
// PPTX (PowerPoint) — Slide Inspect, Read, Create & Style-Preserving Patch
// ===========================================================================

fn sorted_slide_entries(archive: &ZipArchive<File>) -> Vec<(usize, String)> {
    let mut slides: Vec<(usize, String)> = archive
        .file_names()
        .filter_map(|name| {
            let rest = name.strip_prefix("ppt/slides/slide")?;
            let num_str = rest.strip_suffix(".xml")?;
            let num: usize = num_str.parse().ok()?;
            Some((num, name.to_string()))
        })
        .collect();
    slides.sort_by_key(|(num, _)| *num);
    slides
}

fn extract_drawingml_paragraphs(xml: &str) -> Vec<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut paragraphs = Vec::new();
    let mut in_p = false;
    let mut in_t = false;
    let mut current = String::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                b"a:p" => {
                    in_p = true;
                    current.clear();
                }
                b"a:t" if in_p => in_t = true,
                _ => {}
            },
            Ok(Event::Text(ref e)) if in_p && in_t => {
                if let Ok(unescaped) = e.unescape() {
                    current.push_str(&unescaped);
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                b"a:t" => in_t = false,
                b"a:p" if in_p => {
                    let trimmed = current.trim().to_string();
                    if !trimmed.is_empty() {
                        paragraphs.push(trimmed);
                    }
                    in_p = false;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    paragraphs
}

pub fn inspect_pptx(path: &Path, display_path: &str) -> Result<String> {
    let file = File::open(path).with_context(|| format!("Failed to open '{}'", display_path))?;
    let mut archive = ZipArchive::new(file).context("Invalid PPTX zip archive")?;
    let slides = sorted_slide_entries(&archive);

    let mut out = format!(
        "# PPTX Inspect: {} ({} slides)\n",
        display_path,
        slides.len()
    );

    for (num, entry_name) in slides {
        let xml = read_zip_entry_string(&mut archive, &entry_name).unwrap_or_default();
        let paras = extract_drawingml_paragraphs(&xml);
        let title = paras
            .first()
            .map(|s| s.chars().take(80).collect::<String>())
            .unwrap_or_else(|| "(untitled slide)".to_string());
        out.push_str(&format!(
            "- Slide {}: {} ({} text blocks)\n",
            num,
            title,
            paras.len()
        ));
    }

    Ok(out)
}

pub fn read_pptx(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let file = File::open(path).with_context(|| format!("Failed to open '{}'", display_path))?;
    let mut archive = ZipArchive::new(file).context("Invalid PPTX zip archive")?;
    let slides = sorted_slide_entries(&archive);

    let start_slide = args["start_slide"].as_u64().unwrap_or(1).max(1) as usize;
    let end_slide = args["end_slide"]
        .as_u64()
        .map(|v| v as usize)
        .unwrap_or(slides.len());

    let mut out = format!(
        "# PPTX Content: {} (slides {}-{} of {})\n\n",
        display_path,
        start_slide,
        end_slide.min(slides.len()),
        slides.len()
    );

    for (num, entry_name) in slides {
        if num < start_slide || num > end_slide {
            continue;
        }
        let xml = read_zip_entry_string(&mut archive, &entry_name).unwrap_or_default();
        let paras = extract_drawingml_paragraphs(&xml);
        out.push_str(&format!("## Slide {}\n", num));
        for p in paras {
            out.push_str(&format!("- {}\n", p));
        }

        let notes_name = format!("ppt/notesSlides/notesSlide{}.xml", num);
        if let Ok(notes_xml) = read_zip_entry_string(&mut archive, &notes_name) {
            let notes = extract_drawingml_paragraphs(&notes_xml);
            if !notes.is_empty() {
                out.push_str(&format!("  > Notes: {}\n", notes.join(" / ")));
            }
        }
        out.push('\n');
    }

    Ok(out)
}

/// Create a clean multi-slide `.pptx` presentation from `{ "slides": [{ "title": "...", "bullets": [...] }] }`.
pub fn create_pptx(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let slides_arr = args["slides"]
        .as_array()
        .context("create pptx requires `slides` array of { title, bullets }")?;
    if slides_arr.is_empty() {
        anyhow::bail!("`slides` array cannot be empty");
    }

    let file = File::create(path).with_context(|| format!("Failed to create '{}'", display_path))?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let mut slide_overrides = String::new();
    let mut pres_rels = String::new();
    let mut sld_id_list = String::new();

    for (idx, slide_val) in slides_arr.iter().enumerate() {
        let num = idx + 1;
        let r_id = format!("rId{}", num + 1);
        let sld_id = 256 + idx;

        slide_overrides.push_str(&format!(
            r#"<Override PartName="/ppt/slides/slide{num}.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>"#
        ));
        pres_rels.push_str(&format!(
            r#"<Relationship Id="{r_id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide{num}.xml"/>"#
        ));
        sld_id_list.push_str(&format!(r#"<p:sldId id="{sld_id}" r:id="{r_id}"/>"#));

        let title = slide_val["title"].as_str().unwrap_or("");
        let mut bullet_xml = String::new();
        if let Some(bullets) = slide_val["bullets"].as_array() {
            for b in bullets {
                if let Some(text) = b.as_str() {
                    bullet_xml.push_str(&format!(
                        r#"<a:p><a:r><a:rPr lang="zh-TW" sz="2000"/><a:t>{}</a:t></a:r></a:p>"#,
                        xml_escape(text)
                    ));
                }
            }
        } else if let Some(body) = slide_val["body"].as_str() {
            for line in body.lines() {
                bullet_xml.push_str(&format!(
                    r#"<a:p><a:r><a:rPr lang="zh-TW" sz="2000"/><a:t>{}</a:t></a:r></a:p>"#,
                    xml_escape(line)
                ));
            }
        }
        if bullet_xml.is_empty() {
            bullet_xml.push_str("<a:p/>");
        }

        let slide_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr/>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="457200" y="274638"/><a:ext cx="8229600" cy="1143000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr>
        <p:txBody>
          <a:bodyPr/><a:lstStyle/>
          <a:p><a:r><a:rPr lang="zh-TW" sz="3200" b="1"/><a:t>{}</a:t></a:r></a:p>
        </p:txBody>
      </p:sp>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="3" name="Content"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="457200" y="1600200"/><a:ext cx="8229600" cy="4525963"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr>
        <p:txBody>
          <a:bodyPr/><a:lstStyle/>
          {}
        </p:txBody>
      </p:sp>
    </p:spTree>
  </p:cSld>
</p:sld>"#,
            xml_escape(title),
            bullet_xml
        );

        zip.start_file(format!("ppt/slides/slide{}.xml", num), opts)?;
        zip.write_all(slide_xml.as_bytes())?;
    }

    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
  {slide_overrides}
</Types>"#
    );

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
</Relationships>"#;

    let presentation_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  {pres_rels}
</Relationships>"#
    );

    let presentation_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
                xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:sldIdLst>{sld_id_list}</p:sldIdLst>
  <p:sldSz cx="9144000" cy="6858000" type="screen4x3"/>
  <p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>"#
    );

    zip.start_file("[Content_Types].xml", opts)?;
    zip.write_all(content_types.as_bytes())?;
    zip.start_file("_rels/.rels", opts)?;
    zip.write_all(root_rels.as_bytes())?;
    zip.start_file("ppt/_rels/presentation.xml.rels", opts)?;
    zip.write_all(presentation_rels.as_bytes())?;
    zip.start_file("ppt/presentation.xml", opts)?;
    zip.write_all(presentation_xml.as_bytes())?;

    zip.finish()?;
    Ok(format!(
        "Created PPTX '{}' with {} slide(s)",
        display_path,
        slides_arr.len()
    ))
}

/// Surgically patch text on a target slide (or across all slides) while preserving
/// original PowerPoint layouts, styles, and media.
pub fn patch_pptx(path: &Path, display_path: &str, args: &Value) -> Result<String> {
    let search = args["search"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("patch pptx requires non-empty `search` text")?;
    let replace = args["replace"]
        .as_str()
        .context("patch pptx requires `replace` text")?;

    let target_entries: Vec<String> = if let Some(slide_num) = args["slide"].as_u64() {
        vec![format!("ppt/slides/slide{}.xml", slide_num)]
    } else {
        let file = File::open(path)?;
        let archive = ZipArchive::new(file)?;
        sorted_slide_entries(&archive)
            .into_iter()
            .map(|(_, name)| name)
            .collect()
    };

    let target_refs: Vec<&str> = target_entries.iter().map(String::as_str).collect();
    let count = patch_ooxml_entries(path, &target_refs, search, replace)?;
    if count == 0 {
        anyhow::bail!("Search text '{}' not found in '{}'", search, display_path);
    }
    Ok(format!(
        "Patched PPTX '{}': replaced {} occurrence(s) across {} target slide(s)",
        display_path,
        count,
        target_entries.len()
    ))
}

/// Rewrite selected XML entries inside an OOXML ZIP archive with XML-escaped
/// replacements while copying all other entries (images, themes, styles) verbatim.
fn patch_ooxml_entries(
    path: &Path,
    target_entries: &[&str],
    search: &str,
    replace: &str,
) -> Result<usize> {
    let escaped_search = xml_escape(search);
    let escaped_replace = xml_escape(replace);

    let src_file = File::open(path)?;
    let mut archive = ZipArchive::new(src_file)?;

    let mut entries_data: Vec<(String, Vec<u8>)> = Vec::with_capacity(archive.len());
    let mut replacements = 0usize;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;

        if target_entries.contains(&name.as_str()) {
            if let Ok(xml) = String::from_utf8(data.clone()) {
                let hits = xml.matches(&escaped_search).count();
                if hits > 0 {
                    replacements += hits;
                    data = xml.replace(&escaped_search, &escaped_replace).into_bytes();
                }
            }
        }
        entries_data.push((name, data));
    }

    if replacements == 0 {
        return Ok(0);
    }

    let tmp_path = path.with_extension("ferrite-tmp-zip");
    {
        let out_file = File::create(&tmp_path)?;
        let mut writer = ZipWriter::new(out_file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in entries_data {
            writer.start_file(name, opts)?;
            writer.write_all(&data)?;
        }
        writer.finish()?;
    }

    std::fs::rename(&tmp_path, path)?;
    Ok(replacements)
}

// ---------------------------------------------------------------------------
// Minimal valid DOCX XML boilerplate
// ---------------------------------------------------------------------------

const DOCX_CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
</Types>"#;

const DOCX_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

const DOCX_DOC_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#;

const DOCX_STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="Title"><w:name w:val="Title"/><w:rPr><w:b/><w:sz w:val="44"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:rPr><w:b/><w:sz w:val="32"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:rPr><w:b/><w:sz w:val="26"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading3"><w:name w:val="heading 3"/><w:rPr><w:b/><w:sz w:val="22"/></w:rPr></w:style>
</w:styles>"#;
