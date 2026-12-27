use std::sync::{Arc, Mutex as StdMutex};

use ferrite_core::agent::CodingAgent;
use ferrite_core::config::Config;
use ferrite_core::context::build_project_context;
use ferrite_core::rpc::StreamChunkSink;
use ferrite_core::storage::{OsSecretStore, RevertReport};
use ferrite_core::telemetry::estimate_tokens;
use ferrite_core::tools::{ToolEventSink, ToolRegistry};
use ferrite_protocol::{
    ChatMessage, SessionInfo, ShadowSnapshotRecord, TokenTelemetrySummary, ToolEvent, ToolGroup,
};
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::State;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

/// Live events streamed from Rust `ferrite-core` directly to the Tauri TypeScript UI.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DesktopStreamEvent {
    Text { delta: String },
    Reasoning { delta: String },
    Tool { event: ToolEvent },
    Done {
        content: String,
        model: String,
        telemetry: Option<TokenTelemetrySummary>,
    },
    Error { message: String },
}

/// Public config view sent to the frontend (never exposes raw API key plaintext).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopConfigDto {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub api_key_configured: bool,
    #[serde(default)]
    pub api_key: Option<String>,
    pub temperature: f32,
    pub timeout_seconds: u64,
    pub reasoning: bool,
    pub max_context_tokens: usize,
    pub max_tool_iterations: usize,
    pub ollama_endpoint: String,
    pub vision_model: String,
    pub shell: String,
}

impl From<&Config> for DesktopConfigDto {
    fn from(c: &Config) -> Self {
        Self {
            provider: c.provider.clone(),
            model: c.model.clone(),
            endpoint: c.endpoint.clone(),
            api_key_configured: !c.api_key.trim().is_empty(),
            api_key: None,
            temperature: c.temperature,
            timeout_seconds: c.timeout_seconds,
            reasoning: c.reasoning,
            max_context_tokens: c.max_context_tokens,
            max_tool_iterations: c.max_tool_iterations,
            ollama_endpoint: c.ollama_endpoint.clone(),
            vision_model: c.vision_model.clone(),
            shell: c.shell.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInspectDto {
    pub overview: String,
    pub estimated_tokens: usize,
    pub bytes: usize,
}

/// Shared application state managed by Tauri (in-process, zero sidecar overhead).
pub struct AppState {
    agent: Arc<AsyncMutex<CodingAgent>>,
    cancel_token: Arc<StdMutex<CancellationToken>>,
    active_tool_channel: Arc<StdMutex<Option<Channel<DesktopStreamEvent>>>>,
}

impl AppState {
    fn initialize() -> Self {
        let config = Config::load_default_secure().unwrap_or_default();
        let active_tool_channel: Arc<StdMutex<Option<Channel<DesktopStreamEvent>>>> =
            Arc::new(StdMutex::new(None));

        let tool_sink_channel = Arc::clone(&active_tool_channel);
        let tool_sink: ToolEventSink = Arc::new(move |event: ToolEvent| {
            if let Ok(guard) = tool_sink_channel.lock() {
                if let Some(ref ch) = *guard {
                    let _ = ch.send(DesktopStreamEvent::Tool { event });
                }
            }
        });

        let agent = CodingAgent::new_with_event_sink(config.clone(), Some(tool_sink))
            .unwrap_or_else(|err| {
                tracing::warn!(
                    "Failed to initialize configured provider ({}); falling back to Ollama defaults",
                    err
                );
                let fallback = Config {
                    provider: "ollama".into(),
                    model: "qwen2.5-coder".into(),
                    endpoint: "http://localhost:11434".into(),
                    ..config
                };
                CodingAgent::new_with_event_sink(fallback, None)
                    .expect("fallback Ollama agent initialization")
            });

        Self {
            agent: Arc::new(AsyncMutex::new(agent)),
            cancel_token: Arc::new(StdMutex::new(CancellationToken::new())),
            active_tool_channel,
        }
    }
}

#[tauri::command]
async fn get_config(state: State<'_, AppState>) -> Result<DesktopConfigDto, String> {
    let agent = state.agent.lock().await;
    Ok(DesktopConfigDto::from(agent.get_config()))
}

#[tauri::command]
async fn save_config(
    state: State<'_, AppState>,
    dto: DesktopConfigDto,
) -> Result<DesktopConfigDto, String> {
    let mut agent = state.agent.lock().await;
    let mut next = agent.get_config().clone();
    next.provider = dto.provider;
    next.model = dto.model;
    next.endpoint = dto.endpoint;
    next.temperature = dto.temperature;
    next.timeout_seconds = dto.timeout_seconds;
    next.reasoning = dto.reasoning;
    next.max_context_tokens = dto.max_context_tokens.max(4096);
    next.max_tool_iterations = dto.max_tool_iterations.clamp(1, 100);
    next.ollama_endpoint = dto.ollama_endpoint;
    next.vision_model = dto.vision_model;
    next.shell = dto.shell;

    if let Some(raw_key) = dto.api_key {
        let trimmed = raw_key.trim();
        if !trimmed.is_empty() && !trimmed.contains('•') && !trimmed.contains('●') {
            next.api_key = trimmed.to_string();
        }
    }

    next.validate().map_err(|e| e.to_string())?;

    let secret_store = OsSecretStore::new();
    if let Err(err) = next.save_secure("config", &secret_store) {
        tracing::warn!("OS keyring unavailable ({}); falling back to config.toml", err);
        next.save("config").map_err(|e| e.to_string())?;
    }

    agent.reconfigure(next).map_err(|e| e.to_string())?;
    Ok(DesktopConfigDto::from(agent.get_config()))
}

#[tauri::command]
async fn list_sessions(state: State<'_, AppState>) -> Result<Vec<SessionInfo>, String> {
    let agent = state.agent.lock().await;
    Ok(agent.list_sessions())
}

#[tauri::command]
async fn create_session(
    state: State<'_, AppState>,
    workspace_root: String,
) -> Result<SessionInfo, String> {
    let mut agent = state.agent.lock().await;
    let id = agent.create_session(&workspace_root);
    let title = agent
        .get_session(&id)
        .map(|s| s.title.clone())
        .unwrap_or_else(|| id.clone());
    Ok(SessionInfo { id, title })
}

#[tauri::command]
async fn delete_session(state: State<'_, AppState>, session_id: String) -> Result<bool, String> {
    let mut agent = state.agent.lock().await;
    Ok(agent.remove_session(&session_id))
}

#[tauri::command]
async fn rename_session(
    state: State<'_, AppState>,
    session_id: String,
    title: String,
) -> Result<bool, String> {
    let mut agent = state.agent.lock().await;
    Ok(agent.rename_session(&session_id, &title))
}

#[tauri::command]
async fn get_session_messages(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<Vec<ChatMessage>, String> {
    let agent = state.agent.lock().await;
    Ok(agent.get_session_messages(&session_id))
}

#[tauri::command]
async fn get_telemetry(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<Option<TokenTelemetrySummary>, String> {
    let agent = state.agent.lock().await;
    Ok(agent.get_session_telemetry(&session_id))
}

#[tauri::command]
async fn get_enabled_toolsets(state: State<'_, AppState>) -> Result<Vec<ToolGroup>, String> {
    let agent = state.agent.lock().await;
    Ok(agent.enabled_tool_groups())
}

#[tauri::command]
async fn enable_toolset(
    state: State<'_, AppState>,
    group: String,
) -> Result<Vec<ToolGroup>, String> {
    let mut agent = state.agent.lock().await;
    match group.to_lowercase().as_str() {
        "code" => {
            agent.enable_tool_group(ToolGroup::Code);
        }
        "document" | "doc" => {
            agent.enable_tool_group(ToolGroup::Document);
        }
        "image" | "img" => {
            agent.enable_tool_group(ToolGroup::Image);
        }
        "all" => {
            agent.enable_tool_group(ToolGroup::Code);
            agent.enable_tool_group(ToolGroup::Document);
            agent.enable_tool_group(ToolGroup::Image);
        }
        other => return Err(format!("Unknown toolset group: {}", other)),
    }
    Ok(agent.enabled_tool_groups())
}

#[tauri::command]
async fn send_message(
    state: State<'_, AppState>,
    session_id: String,
    workspace_root: String,
    message: String,
    on_event: Channel<DesktopStreamEvent>,
) -> Result<(), String> {
    let token = CancellationToken::new();
    if let Ok(mut guard) = state.cancel_token.lock() {
        *guard = token.clone();
    }
    if let Ok(mut ch_guard) = state.active_tool_channel.lock() {
        *ch_guard = Some(on_event.clone());
    }

    let channel_for_sink = on_event.clone();
    let stream_sink: StreamChunkSink = Arc::new(move |chunk| {
        if let Some(reasoning) = chunk.get("reasoning").and_then(|v| v.as_str()) {
            let _ = channel_for_sink.send(DesktopStreamEvent::Reasoning {
                delta: reasoning.to_string(),
            });
        }
        if let Some(content) = chunk.get("content").and_then(|v| v.as_str()) {
            let _ = channel_for_sink.send(DesktopStreamEvent::Text {
                delta: content.to_string(),
            });
        }
    });

    let mut agent = state.agent.lock().await;
    let effective_id = if agent.get_session(&session_id).is_some() {
        session_id
    } else {
        agent.create_session(&workspace_root)
    };

    let result = agent
        .chat_stream_with_cancel(&effective_id, &message, stream_sink, token)
        .await;

    if let Ok(mut ch_guard) = state.active_tool_channel.lock() {
        *ch_guard = None;
    }

    match result {
        Ok(resp) => {
            let telemetry = agent.get_session_telemetry(&resp.session_id);
            let _ = on_event.send(DesktopStreamEvent::Done {
                content: resp.content,
                model: resp.model,
                telemetry,
            });
            Ok(())
        }
        Err(err) => {
            let msg = err.to_string();
            let _ = on_event.send(DesktopStreamEvent::Error {
                message: msg.clone(),
            });
            Err(msg)
        }
    }
}

/// Immediately aborts any in-flight `send_message` stream without waiting for the agent lock.
#[tauri::command]
fn cancel_generation(state: State<'_, AppState>) {
    if let Ok(guard) = state.cancel_token.lock() {
        guard.cancel();
    }
}

#[tauri::command]
async fn list_snapshots(
    state: State<'_, AppState>,
    workspace_root: String,
) -> Result<Vec<ShadowSnapshotRecord>, String> {
    let agent = state.agent.lock().await;
    agent
        .list_snapshots(&workspace_root)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn revert_snapshot(
    state: State<'_, AppState>,
    workspace_root: String,
    tx_id: String,
) -> Result<RevertReport, String> {
    let agent = state.agent.lock().await;
    agent
        .revert_snapshot(&workspace_root, &tx_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn inspect_workspace(workspace_root: String) -> WorkspaceInspectDto {
    let overview = build_project_context(&workspace_root);
    let estimated_tokens = estimate_tokens(&overview);
    let bytes = overview.len();
    WorkspaceInspectDto {
        overview,
        estimated_tokens,
        bytes,
    }
}

/// Rasterize an SVG (e.g. rendered by `mermaid.js`) to a high-DPI PNG inside the workspace.
#[tauri::command]
fn export_svg_to_png(
    workspace_root: String,
    output_rel_path: String,
    svg: String,
    scale: Option<f32>,
    background: Option<String>,
) -> Result<String, String> {
    let full_out =
        ToolRegistry::resolve_workspace_path(&workspace_root, &output_rel_path, "export_svg_to_png")?;
    ferrite_tools_image::svg_to_png(
        &svg,
        &full_out,
        &output_rel_path,
        scale.unwrap_or(2.0),
        background.as_deref(),
    )
    .map_err(|e| e.to_string())
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    let state = AppState::initialize();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            get_config,
            save_config,
            list_sessions,
            create_session,
            delete_session,
            rename_session,
            get_session_messages,
            get_telemetry,
            get_enabled_toolsets,
            enable_toolset,
            send_message,
            cancel_generation,
            list_snapshots,
            revert_snapshot,
            inspect_workspace,
            export_svg_to_png,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Ferrite desktop application");
}
