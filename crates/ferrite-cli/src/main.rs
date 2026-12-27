use std::io::{self, Write};
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::Result;
use ferrite_core::benchmark::run_token_benchmark_suite;
use ferrite_core::config::Config;
use ferrite_core::context::build_project_context;
use ferrite_core::rpc::{RpcHandler, StreamChunkSink};
use ferrite_core::storage::ShadowSnapshotStore;
use ferrite_core::telemetry::estimate_tokens;
use ferrite_core::tools::ToolEventSink;
use ferrite_protocol::{JsonRpcRequest, JsonRpcResponse};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Mutex as AsyncMutex;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_writer(io::stderr)
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("rpc") => run_rpc_server().await,
        Some("status") => run_status(),
        Some("inspect") => {
            let path = args.get(1).map(String::as_str).unwrap_or(".");
            run_inspect(path)
        }
        Some("snapshots") => {
            let path = args.get(1).map(String::as_str).unwrap_or(".");
            run_snapshots(path)
        }
        Some("bench") => run_bench(),
        Some("-h") | Some("--help") | Some("help") => {
            print_help();
            Ok(())
        }
        Some(other) => {
            eprintln!("Unknown subcommand: '{}'\n", other);
            print_help();
            std::process::exit(2);
        }
    }
}

fn print_help() {
    println!(
        "Ferrite v2 — Local-first token-efficient AI harness\n\n\
         USAGE:\n  \
           ferrite [COMMAND]\n\n\
         COMMANDS:\n  \
           rpc             Run async JSON-RPC 2.0 server over stdio (default)\n  \
           status            Show current provider, model, and local storage paths\n  \
           inspect [PATH]    Print compact workspace overview and estimated token cost\n  \
           snapshots [PATH]  List AppData shadow snapshots for a workspace\n  \
           bench             Run the 5-scenario Token Economy benchmark suite\n  \
           help              Show this help message"
    );
}

fn run_status() -> Result<()> {
    let config = Config::load_default_secure()?;
    println!("Ferrite v{}", env!("CARGO_PKG_VERSION"));
    println!("Provider:    {}", config.provider);
    println!("Model:       {}", config.model);
    println!("Endpoint:    {}", config.endpoint);
    println!("API Key set: {}", !config.api_key.is_empty());
    println!("Data dir:    {}", Config::config_dir().display());
    println!(
        "SQLite DB:   {}",
        Config::config_dir().join("ferrite.db").display()
    );
    Ok(())
}

fn run_snapshots(workspace_root: &str) -> Result<()> {
    let store = ShadowSnapshotStore::default_store();
    let records = store.list_snapshots(workspace_root)?;
    if records.is_empty() {
        println!("No shadow snapshots found for '{}'.", workspace_root);
        return Ok(());
    }
    for rec in records {
        println!(
            "{}  [{}]  {}  ({} file(s))",
            rec.tx_id,
            rec.tool,
            rec.summary,
            rec.files.len()
        );
    }
    Ok(())
}

fn run_inspect(workspace_root: &str) -> Result<()> {
    let ctx = build_project_context(workspace_root);
    let est = estimate_tokens(&ctx);
    println!("{}", ctx);
    println!("---");
    println!("Estimated context cost: ~{} tokens ({} bytes)", est, ctx.len());
    Ok(())
}

fn run_bench() -> Result<()> {
    let report = run_token_benchmark_suite()?;
    println!("{}", report.format_markdown_table());
    Ok(())
}

/// Async JSON-RPC 2.0 stdio server.
///
/// Unlike v0.1's synchronous blocking loop, control methods like `stopGeneration`
/// bypass the handler mutex via a shared cancellation channel so in-flight
/// `chatStream` turns can be aborted immediately.
async fn run_rpc_server() -> Result<()> {
    tracing::info!("Ferrite RPC host starting");

    let config = Config::load_default_secure()?;
    let notification_stdout: Arc<StdMutex<io::Stdout>> = Arc::new(StdMutex::new(io::stdout()));

    let write_json = |stdout: &Arc<StdMutex<io::Stdout>>, value: &serde_json::Value| {
        if let Ok(message) = serde_json::to_string(value) {
            if let Ok(mut output) = stdout.lock() {
                let _ = writeln!(output, "{}", message);
                let _ = output.flush();
            }
        }
    };

    let stream_chunk_sink: StreamChunkSink = {
        let shared_stdout = Arc::clone(&notification_stdout);
        Arc::new(move |chunk| {
            let notification = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "streamChunk",
                "params": chunk,
            });
            write_json(&shared_stdout, &notification);
        })
    };

    let tool_event_sink: ToolEventSink = {
        let shared_stdout = Arc::clone(&notification_stdout);
        Arc::new(move |event| {
            let notification = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "toolEvent",
                "params": event,
            });
            write_json(&shared_stdout, &notification);
        })
    };

    let rpc_handler = RpcHandler::with_stream_sink(config, tool_event_sink, stream_chunk_sink)?;
    let cancel_handle = rpc_handler.cancel_handle();
    let handler = Arc::new(AsyncMutex::new(rpc_handler));

    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
            Ok(req) => req,
            Err(e) => {
                let resp = JsonRpcResponse::error(None, -32700, format!("Parse error: {}", e));
                if let Ok(resp_str) = serde_json::to_string(&resp) {
                    if let Ok(mut out) = notification_stdout.lock() {
                        let _ = writeln!(out, "{}", resp_str);
                        let _ = out.flush();
                    }
                }
                continue;
            }
        };

        // Out-of-band cancellation: never block behind an active chatStream turn!
        if req.method == "stopGeneration" {
            cancel_handle.cancel();
            let resp =
                JsonRpcResponse::success(req.id, serde_json::json!({ "status": "stopRequested" }));
            if let Ok(resp_str) = serde_json::to_string(&resp) {
                if let Ok(mut out) = notification_stdout.lock() {
                    let _ = writeln!(out, "{}", resp_str);
                    let _ = out.flush();
                }
            }
            continue;
        }

        let is_shutdown = req.method == "shutdown";
        let handler_clone = Arc::clone(&handler);
        let stdout_clone = Arc::clone(&notification_stdout);

        if is_shutdown {
            let mut h = handler_clone.lock().await;
            let resp = h.handle_request(req).await;
            if let Ok(resp_str) = serde_json::to_string(&resp) {
                if let Ok(mut out) = stdout_clone.lock() {
                    let _ = writeln!(out, "{}", resp_str);
                    let _ = out.flush();
                }
            }
            break;
        }

        tokio::spawn(async move {
            let mut h = handler_clone.lock().await;
            let resp = h.handle_request(req).await;
            if let Ok(resp_str) = serde_json::to_string(&resp) {
                if let Ok(mut out) = stdout_clone.lock() {
                    let _ = writeln!(out, "{}", resp_str);
                    let _ = out.flush();
                }
            }
        });
    }

    tracing::info!("stdin closed, shutting down");
    Ok(())
}
