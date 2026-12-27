use ferrite_core::config::Config;
use ferrite_core::context::{
    build_project_context, build_tools_prompt, MAX_CONTEXT_TREE_ENTRIES,
};
use ferrite_core::providers::deepseek::DeepSeekProvider;
use ferrite_core::providers::{AiProvider, ChatUsage};
use ferrite_core::rpc::{JsonRpcRequest, RpcHandler};
use ferrite_core::telemetry::{estimate_tokens, estimate_turn_cost_usd, SessionTelemetry};
use ferrite_core::tools::command::{truncate_command_output, COMMAND_OUTPUT_MAX_BYTES};
use ferrite_core::tools::file_ops::{
    LIST_FILES_DEFAULT_MAX_ENTRIES, READ_FILE_DEFAULT_MAX_LINES, SEARCH_FILES_DEFAULT_MAX_RESULTS,
};
use ferrite_core::tools::{ToolEvent, ToolName, ToolRegistry};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ferrite-phase0-test-{}-{}",
        std::process::id(),
        tag
    ));
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn native_tools_prompt_does_not_duplicate_tool_schemas() {
    let registry = ToolRegistry::new();
    let defs = registry.get_definitions();

    let xml_prompt = build_tools_prompt(defs, false);
    let native_prompt = build_tools_prompt(defs, true);

    assert!(
        native_prompt.len() * 5 < xml_prompt.len(),
        "native tools prompt ({} bytes) should be dramatically smaller than XML prompt ({} bytes)",
        native_prompt.len(),
        xml_prompt.len()
    );
    assert!(!native_prompt.contains("### read_file"));
    assert!(!native_prompt.contains("### apply_diff"));
    assert!(native_prompt.contains("native function calls"));
}

#[test]
fn project_context_caps_large_workspace_entries() {
    let ws = temp_ws("compact-ctx");
    for i in 0..80 {
        std::fs::write(ws.join(format!("file_{:03}.txt", i)), "x").expect("write");
    }
    std::fs::create_dir_all(ws.join("nested/deep")).expect("mkdir");
    std::fs::write(ws.join("nested/deep/hidden_from_top.rs"), "fn a() {}").expect("write");

    let ctx = build_project_context(ws.to_str().unwrap());
    assert!(ctx.contains("(+41 more; use list_files)") || ctx.contains("use list_files"));
    assert!(
        !ctx.contains("hidden_from_top.rs"),
        "deep files must not bloat top-level overview"
    );
    let file_lines = ctx.lines().filter(|l| l.starts_with("file_")).count();
    assert!(file_lines <= MAX_CONTEXT_TREE_ENTRIES);
}

#[tokio::test]
async fn read_file_truncates_large_file_by_default_and_reports_stats() {
    let ws = temp_ws("read-cap");
    let big: String = (1..=600)
        .map(|i| format!("line number {} with some payload\n", i))
        .collect();
    std::fs::write(ws.join("big.txt"), &big).expect("write big file");

    let registry = ToolRegistry::new();
    let result = registry
        .execute(
            ToolName::ReadFile,
            json!({"path": "big.txt"}),
            ws.to_str().unwrap(),
        )
        .await;

    assert!(result.success);
    assert!(result.content.contains("truncated: showing lines 1-250 of 600"));
    assert!(result.content.contains("start_line=251"));
    let stats = result.stats.expect("stats should be attached");
    assert!(stats.truncated);
    assert_eq!(stats.raw_lines, 600);
    assert_eq!(stats.emitted_lines, READ_FILE_DEFAULT_MAX_LINES);
}

#[tokio::test]
async fn search_files_caps_matches_and_clips_minified_lines() {
    let ws = temp_ws("search-cap");
    let long_suffix = "a".repeat(400);
    let mut content = String::new();
    for i in 0..120 {
        content.push_str(&format!("needle_{:03} {}\n", i, long_suffix));
    }
    std::fs::write(ws.join("minified.js"), &content).expect("write");

    let registry = ToolRegistry::new();
    let result = registry
        .execute(
            ToolName::SearchFiles,
            json!({"pattern": "needle_", "path": "."}),
            ws.to_str().unwrap(),
        )
        .await;

    assert!(result.success);
    assert!(result.content.contains("truncated:"));
    let stats = result.stats.expect("stats");
    assert!(stats.truncated);
    assert_eq!(stats.raw_lines, 120);
    assert!(stats.emitted_lines <= SEARCH_FILES_DEFAULT_MAX_RESULTS);
    assert!(stats.raw_bytes > stats.emitted_bytes);
}

#[tokio::test]
async fn list_files_caps_large_directory() {
    let ws = temp_ws("list-cap");
    for i in 0..150 {
        std::fs::write(ws.join(format!("item_{:03}.md", i)), "hi").expect("write");
    }

    let registry = ToolRegistry::new();
    let result = registry
        .execute(
            ToolName::ListFiles,
            json!({"path": ".", "recursive": false}),
            ws.to_str().unwrap(),
        )
        .await;

    assert!(result.success);
    assert!(result.content.contains("truncated:"));
    let stats = result.stats.expect("stats");
    assert!(stats.truncated);
    assert_eq!(stats.raw_lines, 150);
    assert_eq!(stats.emitted_lines, LIST_FILES_DEFAULT_MAX_ENTRIES);
}

#[test]
fn command_output_truncation_keeps_head_tail_and_utf8_boundaries() {
    let chunk = "測試輸出行 ABCDEFGHIJ 0123456789\n";
    let huge = format!("HEAD_MARKER\n{}TAIL_MARKER\n", chunk.repeat(600));
    assert!(huge.len() > COMMAND_OUTPUT_MAX_BYTES);

    let (truncated, was_truncated) = truncate_command_output(&huge);
    assert!(was_truncated);
    assert!(truncated.contains("HEAD_MARKER"));
    assert!(truncated.contains("TAIL_MARKER"));
    assert!(truncated.contains("truncated"));
    assert!(truncated.len() < huge.len());
}

#[test]
fn deepseek_response_parses_cache_hit_tokens_and_telemetry_cost() {
    let provider = DeepSeekProvider::new(&Config::default()).expect("provider");
    let body = r#"{
        "id": "ds_1",
        "object": "chat.completion",
        "created": 100,
        "model": "deepseek-chat",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": "ok" },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10000,
            "completion_tokens": 500,
            "total_tokens": 10500,
            "prompt_cache_hit_tokens": 8000,
            "prompt_cache_miss_tokens": 2000
        }
    }"#;

    let resp = provider.parse_response(body).expect("parse deepseek");
    let usage = resp.usage.expect("usage present");
    assert_eq!(usage.effective_cached_tokens(), 8000);
    assert!((usage.cache_hit_ratio() - 0.8).abs() < 1e-6);

    let mut telemetry = SessionTelemetry::new();
    telemetry.record_usage("deepseek", "deepseek-chat", &usage);
    let summary = telemetry.summary();
    assert_eq!(summary.total_requests, 1);
    assert_eq!(summary.total_cached_tokens, 8000);
    assert!((summary.cache_hit_rate - 0.8).abs() < 1e-6);

    // Cached cost must be strictly lower than uncached cost
    let uncached_cost = estimate_turn_cost_usd("deepseek", "deepseek-chat", 10000, 0, 500);
    assert!(summary.estimated_cost_usd < uncached_cost);

    // Ollama is always $0.0
    assert_eq!(
        estimate_turn_cost_usd("ollama", "qwen2.5-coder", 10000, 0, 500),
        0.0
    );
}

#[test]
fn cjk_token_estimator_returns_reasonable_counts() {
    assert_eq!(estimate_tokens(""), 0);
    let en = estimate_tokens("hello world this is a test sentence");
    let zh = estimate_tokens("這是一段用來測試中文估算的句子");
    assert!((5..=20).contains(&en));
    assert!((8..=20).contains(&zh));
}

#[tokio::test]
async fn rpc_get_telemetry_returns_summary() {
    let config = Config {
        provider: "ollama".to_string(),
        endpoint: "http://localhost:11434".to_string(),
        ..Default::default()
    };

    let tool_sink: Arc<dyn Fn(ToolEvent) + Send + Sync> = Arc::new(|_| {});
    let stream_sink: Arc<dyn Fn(serde_json::Value) + Send + Sync> = Arc::new(|_| {});
    let mut handler =
        RpcHandler::with_stream_sink(config, tool_sink, stream_sink).expect("handler");

    let init = handler
        .handle_request(JsonRpcRequest {
            id: Some(json!(1)),
            method: "initialize".into(),
            params: json!({ "workspaceRoot": "." }),
        })
        .await;
    let init_val = serde_json::to_value(&init).unwrap();
    let session_id = init_val["result"]["sessionId"].as_str().unwrap().to_string();

    let tel = handler
        .handle_request(JsonRpcRequest {
            id: Some(json!(2)),
            method: "getTelemetry".into(),
            params: json!({ "sessionId": session_id }),
        })
        .await;
    let tel_val = serde_json::to_value(&tel).unwrap();
    assert_eq!(tel_val["result"]["telemetry"]["total_requests"], 0);
    assert_eq!(tel_val["result"]["telemetry"]["total_tool_calls"], 0);
}

#[test]
fn chat_usage_computes_effective_total_when_omitted() {
    let usage = ChatUsage {
        prompt_tokens: 120,
        completion_tokens: 30,
        total_tokens: 0,
        ..Default::default()
    };
    assert_eq!(usage.effective_total_tokens(), 150);
}
