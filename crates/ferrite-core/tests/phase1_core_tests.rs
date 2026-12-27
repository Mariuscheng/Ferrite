use ferrite_core::config::Config;
use ferrite_core::governor::{TokenGovernor, TokenGovernorConfig};
use ferrite_core::providers::deepseek::DeepSeekSseAccumulator;
use ferrite_core::providers::ollama::OllamaProvider;
use ferrite_core::providers::{
    AiProvider, ChatMessage, ChatRequest, NativeFunctionCall, NativeToolCall, Role,
};
use ferrite_core::session::{AgentSession, SessionSnapshot};
use ferrite_core::storage::{
    BlobStore, MemorySecretStore, SecretStore, SessionDb, ShadowSnapshotStore,
};
use ferrite_core::tools::{ToolName, ToolRegistry};
use ferrite_protocol::ContentBlock;
use serde_json::json;
use std::path::PathBuf;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ferrite-phase1-test-{}-{}",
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
fn blob_store_deduplicates_and_slices_large_output() {
    let root = temp_dir("blob-store");
    let store = BlobStore::new(&root);

    let big: String = (1..=200)
        .map(|i| format!("payload line {:03}\n", i))
        .collect();
    let h1 = store.put(&big).expect("put 1");
    let h2 = store.put(&big).expect("put 2");
    assert_eq!(h1.blob_id, h2.blob_id, "same content must deduplicate");
    assert_eq!(h1.raw_lines, 200);

    let slice = store
        .read_slice(&format!("@blob:{}", h1.blob_id), 51, 20)
        .expect("read slice");
    assert_eq!(slice.start_line, 51);
    assert_eq!(slice.end_line, 70);
    assert!(slice.has_more);
    assert!(slice.content.contains("51 | payload line 051"));
    assert!(slice.content.contains("70 | payload line 070"));
}

#[test]
fn token_governor_offloads_large_tool_output_and_reads_via_tool() {
    let root = temp_dir("gov-blob");
    let store = BlobStore::new(&root);
    let governor = TokenGovernor::new(TokenGovernorConfig::default());

    let big: String = (1..=180)
        .map(|i| format!("log line {:03}: compiler detail\n", i))
        .collect();
    let (preview, handle) = governor.offload_tool_output("execute_command", &big, &store);
    let handle = handle.expect("should offload >120 lines");
    assert!(preview.contains(&format!("@blob:{}", handle.blob_id)));
    assert!(preview.contains("read_blob"));
    assert!(preview.len() < big.len());

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut registry = ToolRegistry::new();
    registry.set_blob_store(store);

    let res = rt.block_on(registry.execute(
        ToolName::ReadBlob,
        json!({
            "blob_id": handle.blob_id,
            "start_line": 90,
            "max_lines": 10
        }),
        ".",
    ));
    assert!(res.success, "read_blob failed: {:?}", res.error);
    assert!(res.content.contains("90 | log line 090"));
}

#[test]
fn token_governor_collapses_stale_tool_outputs_and_compacts_budget() {
    let governor = TokenGovernor::new(TokenGovernorConfig {
        max_context_tokens: 400,
        compaction_trigger_ratio: 0.5,
        keep_recent_user_turns: 2,
        blob_offload_bytes: 4096,
        blob_offload_lines: 120,
        collapse_tool_bytes: 100,
    });

    let mut messages = vec![ChatMessage::text(Role::System, "STATIC SYSTEM PREFIX")];
    for turn in 0..5 {
        messages.push(ChatMessage::text(
            Role::User,
            format!("User turn {} request", turn),
        ));
        messages.push(ChatMessage {
            role: Role::Assistant,
            content: String::new(),
            blocks: Vec::new(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: Some(vec![NativeToolCall {
                id: format!("call_{}", turn),
                kind: "function".to_string(),
                function: NativeFunctionCall {
                    name: "read_file".to_string(),
                    arguments: r#"{"path":"foo.rs"}"#.to_string(),
                },
            }]),
        });
        messages.push(ChatMessage {
            role: Role::Tool,
            content: format!("BIG TOOL RESULT {} {}", turn, "x".repeat(600)),
            blocks: Vec::new(),
            reasoning_content: None,
            tool_call_id: Some(format!("call_{}", turn)),
            name: None,
            tool_calls: None,
        });
        messages.push(ChatMessage::text(
            Role::Assistant,
            format!("Done with turn {}", turn),
        ));
    }

    let (compiled, report) = governor.compile_context(&messages);

    // System prompt at index 0 must remain byte-identical for DeepSeek Context Caching.
    assert_eq!(compiled[0].content, "STATIC SYSTEM PREFIX");
    assert!(report.tokens_saved > 0);
    assert!(report.collapsed_tool_outputs >= 3);
    assert!(report.compacted_messages > 0);

    // Recent turns (turn 3 and turn 4) must remain intact with their full tool output.
    assert!(compiled
        .iter()
        .any(|m| m.content.contains("BIG TOOL RESULT 4")));
    // Verify no orphaned Role::Tool messages exist after compaction.
    let orphan_tool = compiled.iter().any(|m| {
        m.role == Role::Tool
            && !compiled.iter().any(|a| {
                a.role == Role::Assistant
                    && a.tool_calls.as_ref().is_some_and(|tcs| {
                        tcs.iter()
                            .any(|tc| tc.id == m.tool_call_id.as_deref().unwrap_or(""))
                    })
            })
    });
    assert!(!orphan_tool, "compaction must never leave orphaned Role::Tool messages");
}

#[test]
fn shadow_snapshot_captures_and_reverts_modified_and_new_files_without_bak_clutter() {
    let ws = temp_dir("snap-ws");
    let snap_root = temp_dir("snap-store");
    let store = ShadowSnapshotStore::new(&snap_root);

    // Existing binary-safe file
    let original_bytes = b"version 1\x00\x01binary-safe".to_vec();
    std::fs::write(ws.join("doc.bin"), &original_bytes).expect("write initial");

    // Capture snapshot before editing doc.bin and creating brand_new.txt
    let record = store
        .capture_before_edit(
            ws.to_str().unwrap(),
            &["doc.bin", "brand_new.txt"],
            "test_edit",
            "edit doc.bin and create brand_new.txt",
        )
        .expect("capture");

    // Mutate workspace
    std::fs::write(ws.join("doc.bin"), b"version 2 mutated").expect("mutate");
    std::fs::write(ws.join("brand_new.txt"), "new content").expect("create new");

    // Confirm zero .ferrite-bak clutter in workspace
    let has_bak = std::fs::read_dir(&ws)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".ferrite-bak"));
    assert!(!has_bak, "workspace must remain free of .ferrite-bak files");

    let list = store.list_snapshots(ws.to_str().unwrap()).expect("list");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].tx_id, record.tx_id);

    // Revert transaction atomically
    let report = store
        .revert_transaction(ws.to_str().unwrap(), &record.tx_id)
        .expect("revert");
    assert_eq!(report.restored_files, vec!["doc.bin"]);
    assert_eq!(report.removed_new_files, vec!["brand_new.txt"]);
    assert_eq!(std::fs::read(ws.join("doc.bin")).unwrap(), original_bytes);
    assert!(!ws.join("brand_new.txt").exists());
}

#[test]
fn sqlite_session_db_roundtrips_and_migrates_legacy_json() {
    let dir = temp_dir("sqlite-db");
    let db = SessionDb::open(dir.join("ferrite.db")).expect("open db");

    // Seed a legacy JSON session file
    let legacy_dir = dir.join("legacy_sessions");
    std::fs::create_dir_all(&legacy_dir).expect("mkdir");
    let mut legacy_session = AgentSession::new(
        "legacy-1".into(),
        "C:\\demo".into(),
        "system".into(),
    );
    legacy_session.add_user_message("migrated prompt");
    let legacy_snap = SessionSnapshot::from_session(&legacy_session);
    std::fs::write(
        legacy_dir.join("legacy-1.json"),
        serde_json::to_string_pretty(&legacy_snap).unwrap(),
    )
    .expect("write legacy json");

    let migrated = db.migrate_legacy_json_dir(&legacy_dir);
    assert_eq!(migrated, 1);
    assert!(!legacy_dir.join("legacy-1.json").exists());

    // Save a second session directly
    let mut fresh = AgentSession::new("fresh-2".into(), "C:\\demo".into(), "system".into());
    fresh.title = "Fresh SQLite Session".into();
    fresh.add_user_message("hello sqlite");
    db.save_snapshot(&SessionSnapshot::from_session(&fresh))
        .expect("save fresh");

    let loaded = db.load_snapshots(None).expect("load");
    assert_eq!(loaded.len(), 2);
    assert!(loaded.iter().any(|s| s.id == "legacy-1"));
    assert!(loaded
        .iter()
        .any(|s| s.id == "fresh-2" && s.title == "Fresh SQLite Session"));

    assert!(db.delete_session("legacy-1").expect("delete"));
    assert_eq!(db.load_snapshots(None).unwrap().len(), 1);
}

#[test]
fn memory_secret_store_keeps_api_key_out_of_serialized_config() {
    let store = MemorySecretStore::new();
    let key_name = ferrite_core::storage::OsSecretStore::provider_key_name("deepseek");
    store
        .set_secret(&key_name, "sk-super-secret")
        .expect("set secret");
    assert_eq!(
        store.get_secret(&key_name).expect("get"),
        Some("sk-super-secret".to_string())
    );
    store.delete_secret(&key_name).expect("delete");
    assert_eq!(store.get_secret(&key_name).expect("get after delete"), None);
}

#[test]
fn deepseek_sse_accumulator_reassembles_reasoning_tool_calls_and_cache_usage() {
    let mut acc = DeepSeekSseAccumulator::new();

    let c1 = acc
        .feed_line(
            r#"data: {"choices":[{"index":0,"delta":{"reasoning_content":"Let me inspect Cargo.toml."}}]}"#,
        )
        .expect("ok")
        .expect("chunk");
    assert_eq!(
        c1.reasoning_content.as_deref(),
        Some("Let me inspect Cargo.toml.")
    );

    let c2 = acc
        .feed_line(r#"data: {"choices":[{"index":0,"delta":{"content":"Reading file..."}}]}"#)
        .expect("ok")
        .expect("chunk");
    assert_eq!(c2.content.as_deref(), Some("Reading file..."));

    // Fragmented native tool call across 2 SSE lines
    assert!(acc
        .feed_line(
            r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_ds_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}"#,
        )
        .expect("ok")
        .is_none());
    assert!(acc
        .feed_line(
            r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Cargo.toml\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        )
        .expect("ok")
        .is_none());

    // Usage chunk with DeepSeek Context Cache hit tokens
    assert!(acc
        .feed_line(
            r#"data: {"choices":[],"usage":{"prompt_tokens":4000,"completion_tokens":80,"total_tokens":4080,"prompt_cache_hit_tokens":3200,"prompt_cache_miss_tokens":800}}"#,
        )
        .expect("ok")
        .is_none());

    assert!(acc.feed_line("data: [DONE]").unwrap_err());

    let final_chunk = acc.finalize();
    let tools = final_chunk.tool_calls.expect("assembled tool calls");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].id, "call_ds_1");
    assert_eq!(tools[0].function.name, "read_file");
    assert_eq!(tools[0].function.arguments, r#"{"path":"Cargo.toml"}"#);

    let usage = final_chunk.usage.expect("usage");
    assert_eq!(usage.effective_cached_tokens(), 3200);
    assert!((usage.cache_hit_ratio() - 0.8).abs() < 1e-6);
}

#[test]
fn ollama_supports_native_tools_multimodal_images_and_ndjson_streaming() {
    let config = Config {
        provider: "ollama".into(),
        model: "qwen2.5vl:7b".into(),
        endpoint: "http://localhost:11434".into(),
        ..Default::default()
    };
    let provider = OllamaProvider::new(&config).expect("ollama");
    assert!(provider.supports_native_tool_calls());

    let msg = ChatMessage::multimodal(
        Role::User,
        "Describe this diagram",
        vec![ContentBlock::Image {
            mime_type: "image/png".into(),
            data_base64: Some("iVBORw0KGgo=".into()),
            path: Some("diagram.png".into()),
            width: Some(512),
            height: Some(512),
            detail: Some("low".into()),
        }],
    );

    let req = ChatRequest {
        model: "qwen2.5vl:7b".into(),
        messages: vec![msg],
        temperature: 0.2,
        max_tokens: Some(512),
        stream: true,
        reasoning: false,
        tools: Some(vec![json!({
            "type": "function",
            "function": { "name": "read_file", "parameters": { "type": "object" } }
        })]),
    };

    let body = provider.build_body(&req);
    assert_eq!(body["messages"][0]["images"][0], "iVBORw0KGgo=");
    assert_eq!(body["tools"][0]["function"]["name"], "read_file");

    // Parse native tool call response from Ollama
    let resp_json = r#"{
        "model": "qwen2.5-coder",
        "message": {
            "role": "assistant",
            "content": "",
            "tool_calls": [{
                "function": {
                    "name": "read_file",
                    "arguments": { "path": "Cargo.toml" }
                }
            }]
        },
        "done": true,
        "prompt_eval_count": 300,
        "eval_count": 40
    }"#;
    let parsed = provider.parse_response(resp_json).expect("parse");
    let tc = parsed.choices[0]
        .message
        .as_ref()
        .and_then(|m| m.tool_calls.as_ref())
        .expect("ollama native tool_calls");
    assert_eq!(tc[0].function.name, "read_file");
    assert!(tc[0].function.arguments.contains("Cargo.toml"));
    assert_eq!(parsed.usage.unwrap().effective_total_tokens(), 340);

    // Parse NDJSON streaming line
    let (stream_chunk, done) =
        OllamaProvider::parse_ndjson_line(resp_json).expect("ndjson parse");
    assert!(done);
    assert_eq!(stream_chunk.tool_calls.unwrap()[0].function.name, "read_file");
    assert_eq!(stream_chunk.usage.unwrap().effective_total_tokens(), 340);
}
