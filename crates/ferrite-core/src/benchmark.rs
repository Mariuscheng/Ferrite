use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use ferrite_protocol::{ChatMessage, NativeFunctionCall, NativeToolCall, Role};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::context::{build_native_tool_defs, build_tools_prompt};
use crate::governor::{TokenGovernor, TokenGovernorConfig};
use crate::storage::BlobStore;
use crate::telemetry::estimate_tokens;
use crate::tools::ToolRegistry;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkCaseResult {
    pub name: String,
    pub baseline_tokens: usize,
    pub ferrite_v2_tokens: usize,
    pub reduction_pct: f64,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkSuiteReport {
    pub cases: Vec<BenchmarkCaseResult>,
    pub total_baseline_tokens: usize,
    pub total_ferrite_v2_tokens: usize,
    pub overall_reduction_pct: f64,
}

impl BenchmarkSuiteReport {
    pub fn format_markdown_table(&self) -> String {
        let mut out = String::from(
            "## Ferrite v2 Token Economy Benchmark Report\n\n\
             | Scenario | Baseline Tokens | Ferrite v2 Tokens | Reduction | Mechanism |\n\
             |---|---:|---:|---:|---|\n",
        );
        for c in &self.cases {
            out.push_str(&format!(
                "| {} | {} | {} | -{:.1}% | {} |\n",
                c.name, c.baseline_tokens, c.ferrite_v2_tokens, c.reduction_pct, c.notes
            ));
        }
        out.push_str(&format!(
            "| **Total** | **{}** | **{}** | **-{:.1}%** | **Combined Token Economy** |\n",
            self.total_baseline_tokens, self.total_ferrite_v2_tokens, self.overall_reduction_pct
        ));
        out
    }
}

fn calc_reduction(baseline: usize, optimized: usize) -> f64 {
    if baseline == 0 {
        return 0.0;
    }
    ((baseline.saturating_sub(optimized) as f64) / (baseline as f64)) * 100.0
}

fn bench_temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ferrite-bench-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);
    dir
}

/// Execute the reproducible 5-scenario Token Economy benchmark using real
/// Ferrite v2 engines (`context`, `ferrite-tools-code`, `ferrite-tools-doc`,
/// `TokenGovernor`, and `BlobStore`).
pub fn run_token_benchmark_suite() -> Result<BenchmarkSuiteReport> {
    let mut cases = Vec::new();
    let registry = ToolRegistry::new();

    // ── Scenario 1: System Prompt & Lazy Tool Schemas ───────────────────────
    let all_defs = registry.get_definitions();
    let active_defs = registry.get_active_definitions();

    // Legacy v0.1 sent prose tool descriptions in system prompt + ALL native tool schemas
    let legacy_prompt_plus_all_schemas = format!(
        "{}\n{}",
        build_tools_prompt(all_defs, false),
        serde_json::to_string(&build_native_tool_defs(all_defs))?
    );
    let v2_prompt_plus_lazy_schemas = format!(
        "{}\n{}",
        build_tools_prompt(&active_defs, true),
        serde_json::to_string(&build_native_tool_defs(&active_defs))?
    );
    let b1 = estimate_tokens(&legacy_prompt_plus_all_schemas);
    let o1 = estimate_tokens(&v2_prompt_plus_lazy_schemas);
    cases.push(BenchmarkCaseResult {
        name: "Prompt + Tool Schemas".into(),
        baseline_tokens: b1,
        ferrite_v2_tokens: o1,
        reduction_pct: calc_reduction(b1, o1),
        notes: "No duplicate prose + Lazy Tool Groups".into(),
    });

    // ── Scenario 2: Code Navigation (Whole File vs Tree-Sitter Outline) ─────
    let tmp = bench_temp_dir("suite");
    let mut sample_rs = String::from("pub struct Service { pub id: u64 }\nimpl Service {\n");
    for i in 0..40 {
        sample_rs.push_str(&format!(
            "    pub fn handle_task_{i}(&self, input: &str) -> usize {{\n\
             \x20       let cleaned = input.trim();\n\
             \x20       let mut acc = cleaned.len();\n\
             \x20       for b in cleaned.bytes() {{ acc = acc.wrapping_add(b as usize); }}\n\
             \x20       acc + {i}\n\
             \x20   }}\n"
        ));
    }
    sample_rs.push_str("}\n");
    let rs_path = tmp.join("service.rs");
    fs::write(&rs_path, &sample_rs)?;

    let outline = ferrite_tools_code::outline_file(&rs_path, "service.rs")?.format_compact();
    let b2 = estimate_tokens(&sample_rs);
    let o2 = estimate_tokens(&outline);
    cases.push(BenchmarkCaseResult {
        name: "Code Navigation (240L Rust)".into(),
        baseline_tokens: b2,
        ferrite_v2_tokens: o2,
        reduction_pct: calc_reduction(b2, o2),
        notes: "tree-sitter `code_outline` vs full read".into(),
    });

    // ── Scenario 3: Office DOCX Inspection (Raw OOXML vs Structural IR) ─────
    let docx_path = tmp.join("report.docx");
    let mut long_md = String::from("# 專案架構報告\n");
    for i in 1..=35 {
        long_md.push_str(&format!(
            "## 第 {} 章：模組設計\n這裡是第 {} 章的詳細規格說明與實作細節，涵蓋效能、可靠性與本機安全性考量。\n",
            i, i
        ));
    }
    ferrite_tools_doc::create_document(
        &docx_path,
        "report.docx",
        &json!({ "title": "年度架構報告", "content": long_md }),
    )?;
    // Measure raw OOXML `word/document.xml` size (what naive XML dump would send)
    let raw_xml_bytes = {
        let f = fs::File::open(&docx_path)?;
        let mut zip = zip::ZipArchive::new(f)?;
        let mut entry = zip.by_name("word/document.xml")?;
        let mut s = String::new();
        std::io::Read::read_to_string(&mut entry, &mut s)?;
        s
    };
    let doc_inspect_out = ferrite_tools_doc::inspect_document(&docx_path, "report.docx")?;
    let b3 = estimate_tokens(&raw_xml_bytes);
    let o3 = estimate_tokens(&doc_inspect_out);
    cases.push(BenchmarkCaseResult {
        name: "DOCX Inspection (35 Sections)".into(),
        baseline_tokens: b3,
        ferrite_v2_tokens: o3,
        reduction_pct: calc_reduction(b3, o3),
        notes: "Structural `doc_inspect` vs raw OOXML".into(),
    });

    // ── Scenario 4: Multi-Turn Context (5 Turns of 8 KB Tool Outputs) ───────
    let blob_store = BlobStore::new(tmp.join("blobs"));
    let governor = TokenGovernor::new(TokenGovernorConfig {
        max_context_tokens: 16_000,
        compaction_trigger_ratio: 0.75,
        keep_recent_user_turns: 2,
        blob_offload_bytes: 4096,
        blob_offload_lines: 120,
        collapse_tool_bytes: 400,
    });

    let big_log: String = (1..=220)
        .map(|i| format!("compiling crate_{:03} — verbose diagnostic payload text line\n", i))
        .collect();

    let mut raw_history = vec![ChatMessage::text(Role::System, "Ferrite System Prompt")];
    let mut v2_history = vec![ChatMessage::text(Role::System, "Ferrite System Prompt")];

    for turn in 0..5 {
        let user_msg = ChatMessage::text(Role::User, format!("Inspect step {}", turn));
        let asst_msg = ChatMessage {
            role: Role::Assistant,
            content: String::new(),
            blocks: Vec::new(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: Some(vec![NativeToolCall {
                id: format!("call_{}", turn),
                kind: "function".into(),
                function: NativeFunctionCall {
                    name: "execute_command".into(),
                    arguments: r#"{"command":"cargo build"}"#.into(),
                },
            }]),
        };

        raw_history.push(user_msg.clone());
        raw_history.push(asst_msg.clone());
        raw_history.push(ChatMessage {
            role: Role::Tool,
            content: big_log.clone(),
            blocks: Vec::new(),
            reasoning_content: None,
            tool_call_id: Some(format!("call_{}", turn)),
            name: None,
            tool_calls: None,
        });

        let (offloaded, _) =
            governor.offload_tool_output("execute_command", &big_log, &blob_store);
        v2_history.push(user_msg);
        v2_history.push(asst_msg);
        v2_history.push(ChatMessage {
            role: Role::Tool,
            content: offloaded,
            blocks: Vec::new(),
            reasoning_content: None,
            tool_call_id: Some(format!("call_{}", turn)),
            name: None,
            tool_calls: None,
        });
    }

    let (compiled_v2, _) = governor.compile_context(&v2_history);
    let b4: usize = raw_history
        .iter()
        .map(|m| estimate_tokens(&m.content))
        .sum();
    let o4: usize = compiled_v2
        .iter()
        .map(|m| estimate_tokens(&m.content))
        .sum();
    cases.push(BenchmarkCaseResult {
        name: "5-Turn Heavy Tool History".into(),
        baseline_tokens: b4,
        ferrite_v2_tokens: o4,
        reduction_pct: calc_reduction(b4, o4),
        notes: "BlobStore offload + stale tool collapsing".into(),
    });

    // ── Scenario 5: Diagram Generation (Mermaid vs Raw SVG) ─────────────────
    let mermaid_src = "flowchart LR\n  A[User] --> B[Token Governor]\n  B --> C[DeepSeek]\n  B --> D[Ollama VLM]\n";
    let png_path = tmp.join("bench_diag.png");
    let raw_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="800" height="400">
        <defs><linearGradient id="g"><stop offset="0%" stop-color="#0f172a"/><stop offset="100%" stop-color="#1e293b"/></linearGradient></defs>
        <rect x="0" y="0" width="800" height="400" fill="url(#g)"/>
        <rect x="40" y="140" width="140" height="80" rx="10" fill="#1e293b" stroke="#38bdf8" stroke-width="2"/>
        <text x="110" y="185" fill="#e2e8f0" text-anchor="middle" font-size="18">User</text>
        <line x1="180" y1="180" x2="260" y2="180" stroke="#38bdf8" stroke-width="2"/>
        <rect x="260" y="140" width="200" height="80" rx="10" fill="#1e293b" stroke="#38bdf8" stroke-width="2"/>
        <text x="360" y="185" fill="#e2e8f0" text-anchor="middle" font-size="18">Token Governor</text>
        <line x1="460" y1="160" x2="560" y2="120" stroke="#38bdf8" stroke-width="2"/>
        <line x1="460" y1="200" x2="560" y2="240" stroke="#38bdf8" stroke-width="2"/>
        <rect x="560" y="80" width="180" height="70" rx="10" fill="#1e293b" stroke="#34d399" stroke-width="2"/>
        <text x="650" y="120" fill="#e2e8f0" text-anchor="middle" font-size="18">DeepSeek</text>
        <rect x="560" y="210" width="180" height="70" rx="10" fill="#1e293b" stroke="#34d399" stroke-width="2"/>
        <text x="650" y="250" fill="#e2e8f0" text-anchor="middle" font-size="18">Ollama VLM</text>
    </svg>"##;
    let _ = ferrite_tools_image::svg_to_png(raw_svg, &png_path, "bench_diag.png", 1.0, None)?;
    let b5 = estimate_tokens(raw_svg);
    let o5 = estimate_tokens(mermaid_src);
    cases.push(BenchmarkCaseResult {
        name: "Diagram Authoring (4-Node)".into(),
        baseline_tokens: b5,
        ferrite_v2_tokens: o5,
        reduction_pct: calc_reduction(b5, o5),
        notes: "Mermaid.js syntax + resvg PNG vs raw SVG".into(),
    });

    let _ = fs::remove_dir_all(&tmp);

    let total_baseline_tokens: usize = cases.iter().map(|c| c.baseline_tokens).sum();
    let total_ferrite_v2_tokens: usize = cases.iter().map(|c| c.ferrite_v2_tokens).sum();
    let overall_reduction_pct = calc_reduction(total_baseline_tokens, total_ferrite_v2_tokens);

    Ok(BenchmarkSuiteReport {
        cases,
        total_baseline_tokens,
        total_ferrite_v2_tokens,
        overall_reduction_pct,
    })
}
