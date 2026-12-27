use ferrite_core::storage::ShadowSnapshotStore;
use ferrite_core::tools::{ToolGroup, ToolName, ToolRegistry};
use serde_json::json;
use std::path::PathBuf;

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ferrite-phase2-test-{}-{}",
        std::process::id(),
        tag
    ));
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    std::fs::create_dir_all(&dir).expect("create temp ws");
    dir
}

#[test]
fn lazy_tool_groups_keep_default_schema_compact_until_enabled() {
    let mut registry = ToolRegistry::new();
    let default_active = registry.get_active_definitions();
    let all_len = registry.get_definitions().len();

    assert!(
        default_active.len() < all_len,
        "default active tools ({}) should exclude lazy Document/Image groups ({} total)",
        default_active.len(),
        all_len
    );
    assert!(!default_active.iter().any(|t| t.name == "doc_inspect"));
    assert!(!default_active.iter().any(|t| t.name == "image_edit"));
    assert!(default_active.iter().any(|t| t.name == "enable_toolset"));
    assert!(default_active.iter().any(|t| t.name == "code_outline"));

    assert!(registry.enable_group(ToolGroup::Document));
    let with_docs = registry.get_active_definitions();
    assert!(with_docs.iter().any(|t| t.name == "doc_inspect"));
    assert!(!with_docs.iter().any(|t| t.name == "image_edit"));

    assert!(registry.enable_group(ToolGroup::Image));
    let with_all = registry.get_active_definitions();
    assert_eq!(with_all.len(), all_len);
}

#[tokio::test]
async fn code_engine_outlines_rust_typescript_python_and_builds_repo_map() {
    let ws = temp_ws("code-engine");
    std::fs::write(
        ws.join("sample.rs"),
        "pub struct Engine {\n    pub id: u32,\n}\nimpl Engine {\n    pub fn run(&self) {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        ws.join("app.ts"),
        "export interface Config { port: number; }\nexport class Server {\n  start() { return 1; }\n}\n",
    )
    .unwrap();
    std::fs::write(
        ws.join("script.py"),
        "class Worker:\n    def execute(self):\n        return True\n\ndef main():\n    pass\n",
    )
    .unwrap();

    let registry = ToolRegistry::new();
    let ws_str = ws.to_str().unwrap();

    let rs_out = registry
        .execute(ToolName::CodeOutline, json!({"path": "sample.rs"}), ws_str)
        .await;
    assert!(rs_out.success, "{:?}", rs_out.error);
    assert!(rs_out.content.contains("struct Engine"));
    assert!(rs_out.content.contains("fn run"));

    let ts_out = registry
        .execute(ToolName::CodeOutline, json!({"path": "app.ts"}), ws_str)
        .await;
    assert!(ts_out.success, "{:?}", ts_out.error);
    assert!(ts_out.content.contains("interface Config"));
    assert!(ts_out.content.contains("class Server"));

    let py_out = registry
        .execute(ToolName::CodeOutline, json!({"path": "script.py"}), ws_str)
        .await;
    assert!(py_out.success, "{:?}", py_out.error);
    assert!(py_out.content.contains("class Worker"));
    assert!(py_out.content.contains("def main"));

    let map = registry
        .execute(ToolName::RepoMap, json!({}), ws_str)
        .await;
    assert!(map.success, "{:?}", map.error);
    assert!(map.content.contains("sample.rs"));
    assert!(map.content.contains("app.ts"));
    assert!(map.content.contains("script.py"));
}

#[tokio::test]
async fn doc_engine_roundtrips_markdown_docx_pptx_xlsx_csv_and_pdf() {
    let ws = temp_ws("doc-engine");
    let snap_dir = temp_ws("doc-snaps");
    let mut registry = ToolRegistry::new();
    registry.set_snapshot_store(ShadowSnapshotStore::new(&snap_dir));
    let ws_str = ws.to_str().unwrap();

    // 1. Markdown create -> inspect -> patch section -> read section
    let md_create = registry
        .execute(
            ToolName::DocCreate,
            json!({
                "path": "report.md",
                "content": "# 專案報告\n\n## 摘要\n舊摘要內容\n\n## 結論\n完成\n"
            }),
            ws_str,
        )
        .await;
    assert!(md_create.success, "{:?}", md_create.error);

    let md_inspect = registry
        .execute(ToolName::DocInspect, json!({"path": "report.md"}), ws_str)
        .await;
    assert!(md_inspect.success);
    assert!(md_inspect.content.contains("摘要"));

    let md_patch = registry
        .execute(
            ToolName::DocPatch,
            json!({"path": "report.md", "section": "摘要", "new_content": "更新後的高效能摘要"}),
            ws_str,
        )
        .await;
    assert!(md_patch.success, "{:?}", md_patch.error);

    let md_read = registry
        .execute(
            ToolName::DocRead,
            json!({"path": "report.md", "section": "摘要"}),
            ws_str,
        )
        .await;
    assert!(md_read.content.contains("更新後的高效能摘要"));

    // 2. DOCX create -> inspect -> patch -> read
    let docx_create = registry
        .execute(
            ToolName::DocCreate,
            json!({
                "path": "spec.docx",
                "title": "系統規格書",
                "content": "# 目標\n打造低 Token 消耗系統\n- 支援繁體中文"
            }),
            ws_str,
        )
        .await;
    assert!(docx_create.success, "{:?}", docx_create.error);

    let docx_inspect = registry
        .execute(ToolName::DocInspect, json!({"path": "spec.docx"}), ws_str)
        .await;
    assert!(docx_inspect.success, "{:?}", docx_inspect.error);
    assert!(docx_inspect.content.contains("系統規格書"));

    let docx_patch = registry
        .execute(
            ToolName::DocPatch,
            json!({"path": "spec.docx", "search": "低 Token 消耗系統", "replace": "極致省 Token Harness"}),
            ws_str,
        )
        .await;
    assert!(docx_patch.success, "{:?}", docx_patch.error);

    let docx_read = registry
        .execute(ToolName::DocRead, json!({"path": "spec.docx"}), ws_str)
        .await;
    assert!(docx_read.content.contains("極致省 Token Harness"));

    // 3. PPTX create -> inspect -> patch slide -> read slide
    let pptx_create = registry
        .execute(
            ToolName::DocCreate,
            json!({
                "path": "deck.pptx",
                "slides": [
                    {"title": "封面頁", "bullets": ["Ferrite v2 簡報"]},
                    {"title": "效能比較", "bullets": ["節省 75% Token"]}
                ]
            }),
            ws_str,
        )
        .await;
    assert!(pptx_create.success, "{:?}", pptx_create.error);

    let pptx_inspect = registry
        .execute(ToolName::DocInspect, json!({"path": "deck.pptx"}), ws_str)
        .await;
    assert!(pptx_inspect.success);
    assert!(pptx_inspect.content.contains("2 slides"));
    assert!(pptx_inspect.content.contains("效能比較"));

    let pptx_patch = registry
        .execute(
            ToolName::DocPatch,
            json!({"path": "deck.pptx", "slide": 2, "search": "75%", "replace": "85%"}),
            ws_str,
        )
        .await;
    assert!(pptx_patch.success, "{:?}", pptx_patch.error);

    let pptx_read = registry
        .execute(
            ToolName::DocRead,
            json!({"path": "deck.pptx", "start_slide": 2, "end_slide": 2}),
            ws_str,
        )
        .await;
    assert!(pptx_read.content.contains("85%"));

    // 4. XLSX create -> inspect -> patch cells -> read
    let xlsx_create = registry
        .execute(
            ToolName::DocCreate,
            json!({
                "path": "budget.xlsx",
                "sheets": [{
                    "name": "Costs",
                    "headers": ["Item", "Tokens"],
                    "rows": [["Prompt", 1200], ["Output", 300]]
                }]
            }),
            ws_str,
        )
        .await;
    assert!(xlsx_create.success, "{:?}", xlsx_create.error);

    let xlsx_patch = registry
        .execute(
            ToolName::DocPatch,
            json!({
                "path": "budget.xlsx",
                "sheet": "Costs",
                "cells": [{"row": 2, "col": 2, "value": 450}],
                "append_rows": [["CacheHit", 900]]
            }),
            ws_str,
        )
        .await;
    assert!(xlsx_patch.success, "{:?}", xlsx_patch.error);

    let xlsx_read = registry
        .execute(
            ToolName::DocRead,
            json!({"path": "budget.xlsx", "sheet": "Costs"}),
            ws_str,
        )
        .await;
    assert!(xlsx_read.success, "{:?}", xlsx_read.error);
    assert!(xlsx_read.content.contains("450"));
    assert!(xlsx_read.content.contains("CacheHit"));

    // 5. PDF create -> merge -> split -> inspect -> read
    let pdf1 = registry
        .execute(
            ToolName::DocCreate,
            json!({"path": "p1.pdf", "title": "Part One", "content": "Hello from PDF one"}),
            ws_str,
        )
        .await;
    assert!(pdf1.success, "{:?}", pdf1.error);

    let pdf2 = registry
        .execute(
            ToolName::DocCreate,
            json!({"path": "p2.pdf", "title": "Part Two", "content": "Hello from PDF two"}),
            ws_str,
        )
        .await;
    assert!(pdf2.success, "{:?}", pdf2.error);

    let merged = registry
        .execute(
            ToolName::PdfMerge,
            json!({"inputs": ["p1.pdf", "p2.pdf"], "output": "merged.pdf"}),
            ws_str,
        )
        .await;
    assert!(merged.success, "{:?}", merged.error);
    assert!(merged.content.contains("2 total pages"));

    let split = registry
        .execute(
            ToolName::PdfSplit,
            json!({"input": "merged.pdf", "pages": [2], "output": "page2.pdf"}),
            ws_str,
        )
        .await;
    assert!(split.success, "{:?}", split.error);

    let pdf_read = registry
        .execute(ToolName::DocRead, json!({"path": "page2.pdf"}), ws_str)
        .await;
    assert!(pdf_read.success, "{:?}", pdf_read.error);
    assert!(pdf_read.content.contains("Hello from PDF two"));
}

#[tokio::test]
async fn image_engine_performs_local_edits_svg_render_annotations_batch_and_vision_prep() {
    let ws = temp_ws("image-engine");
    let snap_dir = temp_ws("image-snaps");
    let mut registry = ToolRegistry::new();
    registry.set_snapshot_store(ShadowSnapshotStore::new(&snap_dir));
    let ws_str = ws.to_str().unwrap();

    // 1. Render inline SVG (like mermaid.js output) -> PNG
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100">
        <rect x="0" y="0" width="200" height="100" fill="#1E293B"/>
        <circle cx="100" cy="50" r="30" fill="#38BDF8"/>
    </svg>"##;
    let rendered = registry
        .execute(
            ToolName::SvgToPng,
            json!({"svg": svg, "output": "diagram.png", "scale": 2.0}),
            ws_str,
        )
        .await;
    assert!(rendered.success, "{:?}", rendered.error);
    assert!(rendered.content.contains("400x200 px"));

    // 2. Inspect image locally (0 Vision tokens)
    let inspected = registry
        .execute(ToolName::ImageInspect, json!({"path": "diagram.png"}), ws_str)
        .await;
    assert!(inspected.success);
    assert!(inspected.content.contains("400 x 200 px"));

    // 3. Multi-op local edit pipeline (crop -> resize -> adjust -> convert to jpg)
    let edited = registry
        .execute(
            ToolName::ImageEdit,
            json!({
                "input": "diagram.png",
                "output": "edited.jpg",
                "quality": 90,
                "ops": [
                    {"op": "crop", "x": 50, "y": 25, "width": 300, "height": 150},
                    {"op": "resize", "width": 150, "keep_aspect": true},
                    {"op": "adjust", "brightness": 10, "contrast": 5.0},
                    {"op": "pad", "top": 10, "bottom": 10, "left": 10, "right": 10, "color": "#FFFFFF"}
                ]
            }),
            ws_str,
        )
        .await;
    assert!(edited.success, "{:?}", edited.error);
    assert!(edited.content.contains("170x95"));

    // 4. Annotate (highlight box + redaction + mosaic)
    let annotated = registry
        .execute(
            ToolName::ImageAnnotate,
            json!({
                "input": "diagram.png",
                "output": "annotated.png",
                "annotations": [
                    {"type": "rect", "x": 20, "y": 20, "width": 100, "height": 60, "color": "#FF3B30", "thickness": 4},
                    {"type": "mosaic", "x": 150, "y": 40, "width": 80, "height": 80, "block_size": 10},
                    {"type": "fill", "x": 260, "y": 20, "width": 80, "height": 30, "color": "#000000"}
                ]
            }),
            ws_str,
        )
        .await;
    assert!(annotated.success, "{:?}", annotated.error);

    // 5. Stitch two images horizontally
    let stitched = registry
        .execute(
            ToolName::ImageComposite,
            json!({
                "mode": "stitch",
                "inputs": ["diagram.png", "annotated.png"],
                "output": "compare.png",
                "direction": "horizontal",
                "gap": 10
            }),
            ws_str,
        )
        .await;
    assert!(stitched.success, "{:?}", stitched.error);
    assert!(stitched.content.contains("810x200"));

    // 6. Batch pipeline across folder
    std::fs::create_dir_all(ws.join("batch_in")).unwrap();
    std::fs::copy(ws.join("diagram.png"), ws.join("batch_in/a.png")).unwrap();
    std::fs::copy(ws.join("annotated.png"), ws.join("batch_in/b.png")).unwrap();

    let batch = registry
        .execute(
            ToolName::ImageBatch,
            json!({
                "input_dir": "batch_in",
                "output_dir": "batch_out",
                "format": "webp",
                "ops": [{"op": "resize", "scale": 0.5}]
            }),
            ws_str,
        )
        .await;
    assert!(batch.success, "{:?}", batch.error);
    assert!(batch.content.contains("Batch edited 2 image(s)"));
    assert!(ws.join("batch_out/a.webp").exists());
    assert!(ws.join("batch_out/b.webp").exists());

    // 7. Vision bridge preprocessing (downscales and encodes compact JPEG base64)
    let (b64, w, h) = ferrite_tools_image::prepare_vision_image_base64(
        &ws.join("compare.png"),
        "low",
        None,
    )
    .expect("vision prep");
    assert!(!b64.is_empty());
    assert!(w <= 768 && h <= 768);
}
