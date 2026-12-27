use serde_json::Value;

use std::sync::{Arc, Mutex as StdMutex};
use tokio_util::sync::CancellationToken;

pub use ferrite_protocol::{JsonRpcError, JsonRpcRequest, JsonRpcResponse, ToolGroup};

use crate::agent::CodingAgent;
use crate::config::Config;
use crate::storage::OsSecretStore;
use crate::tools::ToolEventSink;

/// Sink for streaming chat chunks — called from agent during streaming
pub type StreamChunkSink = Arc<dyn Fn(serde_json::Value) + Send + Sync>;

/// Thread-safe handle allowing immediate out-of-band cancellation (aborts
/// in-flight HTTP streaming via `CancellationToken` without locking `RpcHandler`).
#[derive(Clone)]
pub struct CancelHandle {
    token: Arc<StdMutex<CancellationToken>>,
}

impl CancelHandle {
    pub fn cancel(&self) {
        if let Ok(guard) = self.token.lock() {
            guard.cancel();
        }
    }
}

/// Map reasoning effort levels for compatibility:
/// low/medium → high, xhigh → max
pub fn map_reasoning_effort(effort: &str) -> String {
    match effort.to_lowercase().as_str() {
        "low" | "medium" => "high".into(),
        "xhigh" => "max".into(),
        other => other.into(),
    }
}

// ---------------------------------------------------------------------------
// Parameter extraction helpers — eliminate repetitive `match` chains
// ---------------------------------------------------------------------------

/// Extract a required string parameter, returning an error response if missing.
fn require_string_param(
    id: &Option<Value>,
    params: &Value,
    name: &str,
) -> Result<String, Box<JsonRpcResponse>> {
    params[name]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| {
            Box::new(JsonRpcResponse::error(
                id.clone(),
                -32602,
                format!("Missing required param: {}", name),
            ))
        })
}

/// Extract the `sessionId` parameter (required by many RPC methods).
fn require_session_id(id: &Option<Value>, params: &Value) -> Result<String, Box<JsonRpcResponse>> {
    require_string_param(id, params, "sessionId")
}

/// Extract `workspaceRoot`, defaulting to `"."`.
fn workspace_root(params: &Value) -> String {
    params["workspaceRoot"].as_str().unwrap_or(".").to_string()
}

/// Resolve a session (create if missing), then optionally apply `ideContext`.
fn resolve_session(
    agent: &mut CodingAgent,
    session_id: &str,
    workspace_root: &str,
    params: &Value,
) -> String {
    let effective_id = if agent.get_session(session_id).is_some() {
        session_id.to_string()
    } else {
        tracing::warn!(
            "Session {} not found; creating a new session for workspace {}",
            session_id,
            workspace_root
        );
        agent.create_session(workspace_root)
    };

    if let Some(ide_context) = params.get("ideContext") {
        let _ = agent.set_session_ide_context(&effective_id, ide_context);
    }

    effective_id
}

/// Build the JSON for chat-style responses.
fn chat_response_json(
    session_id: &str,
    model: &str,
    content: &str,
    recovered: bool,
) -> Value {
    serde_json::json!({
        "sessionId": session_id,
        "model": model,
        "content": content,
        "recovered": recovered,
    })
}

// ---------------------------------------------------------------------------
// RpcHandler
// ---------------------------------------------------------------------------

pub struct RpcHandler {
    agent: CodingAgent,
    stream_sink: Option<StreamChunkSink>,
    cancel_token: Arc<StdMutex<CancellationToken>>,
}

impl RpcHandler {
    pub fn with_stream_sink(
        config: Config,
        tool_event_sink: ToolEventSink,
        stream_sink: StreamChunkSink,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            agent: CodingAgent::new_with_event_sink(config, Some(tool_event_sink))?,
            stream_sink: Some(stream_sink),
            cancel_token: Arc::new(StdMutex::new(CancellationToken::new())),
        })
    }

    /// Obtain a cloneable handle that cancels any active `chatStream` turn
    /// immediately without needing to lock `RpcHandler`.
    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            token: Arc::clone(&self.cancel_token),
        }
    }

    pub async fn handle_request(&mut self, req: JsonRpcRequest) -> JsonRpcResponse {
        tracing::debug!("Handling RPC method: {}", req.method);

        match req.method.as_str() {
            "initialize" => {
                let workspace_root = workspace_root(&req.params);
                let session_id = self.agent.create_session(&workspace_root);
                JsonRpcResponse::success(
                    req.id,
                    serde_json::json!({
                        "sessionId": session_id,
                        "workspaceRoot": workspace_root,
                        "status": "ready"
                    }),
                )
            }

            "chatStream" => {
                let session_id = match require_session_id(&req.id, &req.params) {
                    Ok(id) => id,
                    Err(e) => return *e,
                };
                let user_message = match require_string_param(&req.id, &req.params, "message") {
                    Ok(msg) => msg,
                    Err(e) => return *e,
                };
                let ws = workspace_root(&req.params);
                let effective = resolve_session(&mut self.agent, &session_id, &ws, &req.params);

                let sink = match self.stream_sink.clone() {
                    Some(s) => s,
                    None => {
                        return JsonRpcResponse::error(
                            req.id,
                            -32000,
                            "stream sink not configured".into(),
                        );
                    }
                };

                let active_token = CancellationToken::new();
                if let Ok(mut guard) = self.cancel_token.lock() {
                    *guard = active_token.clone();
                }

                let result = self
                    .agent
                    .chat_stream_with_cancel(&effective, &user_message, sink, active_token)
                    .await;

                // Reset token for next request
                if let Ok(mut guard) = self.cancel_token.lock() {
                    *guard = CancellationToken::new();
                }

                match result {
                    Ok(resp) => JsonRpcResponse::success(
                        req.id,
                        chat_response_json(
                            &resp.session_id,
                            &resp.model,
                            &resp.content,
                            effective != session_id,
                        ),
                    ),
                    Err(e) => {
                        JsonRpcResponse::error(req.id, -32000, format!("Agent error: {}", e))
                    }
                }
            }

            "chat" => {
                let session_id = match require_session_id(&req.id, &req.params) {
                    Ok(id) => id,
                    Err(e) => return *e,
                };
                let user_message = match require_string_param(&req.id, &req.params, "message") {
                    Ok(msg) => msg,
                    Err(e) => return *e,
                };
                let ws = workspace_root(&req.params);
                let effective = resolve_session(&mut self.agent, &session_id, &ws, &req.params);

                match self.agent.chat(&effective, &user_message).await {
                    Ok(resp) => JsonRpcResponse::success(
                        req.id,
                        chat_response_json(
                            &resp.session_id,
                            &resp.model,
                            &resp.content,
                            effective != session_id,
                        ),
                    ),
                    Err(e) => JsonRpcResponse::error(req.id, -32000, format!("Agent error: {}", e)),
                }
            }

            "stopGeneration" => {
                if let Ok(guard) = self.cancel_token.lock() {
                    guard.cancel();
                }
                tracing::info!("Cancellation signal sent to active chat turn");
                JsonRpcResponse::success(
                    req.id,
                    serde_json::json!({"status": "stopRequested"}),
                )
            }

            "listSnapshots" => {
                let ws = workspace_root(&req.params);
                match self.agent.list_snapshots(&ws) {
                    Ok(snapshots) => JsonRpcResponse::success(
                        req.id,
                        serde_json::json!({ "snapshots": snapshots }),
                    ),
                    Err(e) => JsonRpcResponse::error(
                        req.id,
                        -32000,
                        format!("Failed to list snapshots: {}", e),
                    ),
                }
            }

            "revertSnapshot" => {
                let ws = workspace_root(&req.params);
                let tx_id = match require_string_param(&req.id, &req.params, "txId") {
                    Ok(t) => t,
                    Err(e) => return *e,
                };
                match self.agent.revert_snapshot(&ws, &tx_id) {
                    Ok(report) => JsonRpcResponse::success(
                        req.id,
                        serde_json::json!({ "report": report }),
                    ),
                    Err(e) => JsonRpcResponse::error(
                        req.id,
                        -32000,
                        format!("Failed to revert snapshot: {}", e),
                    ),
                }
            }

            "enableToolset" => {
                let group = match require_string_param(&req.id, &req.params, "group") {
                    Ok(g) => g,
                    Err(e) => return *e,
                };
                match group.to_lowercase().as_str() {
                    "code" => {
                        self.agent.enable_tool_group(ToolGroup::Code);
                    }
                    "document" | "doc" => {
                        self.agent.enable_tool_group(ToolGroup::Document);
                    }
                    "image" | "img" => {
                        self.agent.enable_tool_group(ToolGroup::Image);
                    }
                    "all" => {
                        self.agent.enable_tool_group(ToolGroup::Code);
                        self.agent.enable_tool_group(ToolGroup::Document);
                        self.agent.enable_tool_group(ToolGroup::Image);
                    }
                    other => {
                        return JsonRpcResponse::error(
                            req.id,
                            -32602,
                            format!("Unknown toolset group: {}", other),
                        );
                    }
                }
                JsonRpcResponse::success(
                    req.id,
                    serde_json::json!({
                        "enabledGroups": self.agent.enabled_tool_groups(),
                    }),
                )
            }

            "readBlob" => {
                let blob_id = match require_string_param(&req.id, &req.params, "blobId") {
                    Ok(b) => b,
                    Err(e) => return *e,
                };
                let start_line = req.params["startLine"].as_u64().unwrap_or(1) as usize;
                let max_lines = req.params["maxLines"].as_u64().unwrap_or(120) as usize;
                match self.agent.read_blob(&blob_id, start_line, max_lines) {
                    Ok(slice) => JsonRpcResponse::success(
                        req.id,
                        serde_json::json!({
                            "blobId": slice.blob_id,
                            "startLine": slice.start_line,
                            "endLine": slice.end_line,
                            "totalLines": slice.total_lines,
                            "hasMore": slice.has_more,
                            "content": slice.content,
                        }),
                    ),
                    Err(e) => JsonRpcResponse::error(
                        req.id,
                        -32000,
                        format!("Failed to read blob: {}", e),
                    ),
                }
            }

            "getTelemetry" => {
                let session_id = match require_session_id(&req.id, &req.params) {
                    Ok(id) => id,
                    Err(e) => return *e,
                };
                match self.agent.get_session_telemetry(&session_id) {
                    Some(summary) => JsonRpcResponse::success(
                        req.id,
                        serde_json::json!({
                            "sessionId": session_id,
                            "telemetry": summary,
                        }),
                    ),
                    None => JsonRpcResponse::error(
                        req.id,
                        -32000,
                        format!("Session {} not found", session_id),
                    ),
                }
            }

            "updateIdeContext" => {
                let session_id = match require_session_id(&req.id, &req.params) {
                    Ok(id) => id,
                    Err(e) => return *e,
                };
                let context = match req.params.get("context") {
                    Some(v) => v,
                    None => {
                        return JsonRpcResponse::error(
                            req.id,
                            -32602,
                            "Missing required param: context".into(),
                        );
                    }
                };

                match self.agent.set_session_ide_context(&session_id, context) {
                    Ok(_) => {
                        JsonRpcResponse::success(req.id, serde_json::json!({"status": "ok"}))
                    }
                    Err(e) => JsonRpcResponse::error(
                        req.id,
                        -32000,
                        format!("Failed to update IDE context: {}", e),
                    ),
                }
            }

            "generateEditPlan" => {
                let session_id = match require_session_id(&req.id, &req.params) {
                    Ok(id) => id,
                    Err(e) => return *e,
                };
                let goal = match require_string_param(&req.id, &req.params, "goal") {
                    Ok(g) => g,
                    Err(e) => return *e,
                };
                let ide_context = req.params.get("ideContext").cloned();

                match self
                    .agent
                    .generate_edit_plan(&session_id, &goal, ide_context)
                    .await
                {
                    Ok(plan) => {
                        JsonRpcResponse::success(req.id, serde_json::json!({ "plan": plan }))
                    }
                    Err(e) => JsonRpcResponse::error(
                        req.id,
                        -32000,
                        format!("Failed to generate edit plan: {}", e),
                    ),
                }
            }

            "runValidation" => {
                let workspace_root = workspace_root(&req.params);
                let commands: Vec<String> = req
                    .params
                    .get("commands")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();

                let results = self
                    .agent
                    .run_validation_commands(&workspace_root, &commands)
                    .await;
                let all_passed = results.iter().all(|r| r.success);

                JsonRpcResponse::success(
                    req.id,
                    serde_json::json!({
                        "allPassed": all_passed,
                        "results": results
                    }),
                )
            }

            "getConfig" => {
                let config = self.agent.get_config();
                JsonRpcResponse::success(
                    req.id,
                    serde_json::json!({
                        "provider": config.provider,
                        "apiKeyConfigured": !config.api_key.is_empty(),
                        "model": config.model,
                        "endpoint": config.endpoint,
                        "temperature": config.temperature,
                        "timeoutSeconds": config.timeout_seconds,
                        "agentName": config.agent_name,
                        "reasoning": config.reasoning,
                        "reasoningEffort": config.reasoning_effort,
                        "shell": config.shell,
                        "maxToolIterations": config.max_tool_iterations,
                    }),
                )
            }

            "updateConfig" => {
                match self.apply_config_update(&req.id, &req.params) {
                    Ok(resp) => resp,
                    Err(resp) => *resp,
                }
            }

            "listSessions" => {
                let sessions = self.agent.list_sessions();
                JsonRpcResponse::success(req.id, serde_json::json!({ "sessions": sessions }))
            }

            "removeSession" => {
                let session_id = match require_session_id(&req.id, &req.params) {
                    Ok(id) => id,
                    Err(e) => return *e,
                };
                let removed = self.agent.remove_session(&session_id);
                JsonRpcResponse::success(
                    req.id,
                    serde_json::json!({ "removed": removed, "sessionId": session_id }),
                )
            }

            "renameSession" => {
                let session_id = match require_session_id(&req.id, &req.params) {
                    Ok(id) => id,
                    Err(e) => return *e,
                };
                let title = match require_string_param(&req.id, &req.params, "title") {
                    Ok(t) => t,
                    Err(e) => return *e,
                };
                let updated = self.agent.rename_session(&session_id, &title);
                JsonRpcResponse::success(
                    req.id,
                    serde_json::json!({ "updated": updated, "sessionId": session_id, "title": title }),
                )
            }

            "getStatus" => {
                let config = self.agent.get_config();
                let sessions = self.agent.list_sessions();
                JsonRpcResponse::success(
                    req.id,
                    serde_json::json!({
                        "provider": config.provider,
                        "model": config.model,
                        "apiKeyConfigured": !config.api_key.is_empty(),
                        "activeSessions": sessions.len(),
                    }),
                )
            }

            "getSessionMessages" => {
                let session_id = match require_session_id(&req.id, &req.params) {
                    Ok(id) => id,
                    Err(e) => return *e,
                };
                let messages = self.agent.get_session_messages(&session_id);
                let terminal_state = self
                    .agent
                    .get_session(&session_id)
                    .and_then(|s| s.metadata.get("terminalState").cloned())
                    .unwrap_or_default();
                JsonRpcResponse::success(
                    req.id,
                    serde_json::json!({
                        "sessionId": session_id,
                        "messages": messages,
                        "terminalState": terminal_state,
                    }),
                )
            }

            "saveTerminalState" => {
                let session_id = match require_session_id(&req.id, &req.params) {
                    Ok(id) => id,
                    Err(e) => return *e,
                };
                let state = match require_string_param(&req.id, &req.params, "state") {
                    Ok(s) => s,
                    Err(e) => return *e,
                };
                let saved = self.agent.save_terminal_state(&session_id, &state);
                JsonRpcResponse::success(
                    req.id,
                    serde_json::json!({ "sessionId": session_id, "saved": saved }),
                )
            }

            "applyDiff" => {
                let workspace_root = workspace_root(&req.params);
                let patch = match require_string_param(&req.id, &req.params, "patch") {
                    Ok(p) => p,
                    Err(e) => return *e,
                };
                let dry_run = req.params["dryRun"].as_bool().unwrap_or(false);
                let fuzz = req.params["fuzz"].as_u64().unwrap_or(3);

                let result = crate::tools::diff_ops::tool_apply_diff(
                    serde_json::json!({
                        "patch": patch,
                        "dry_run": dry_run,
                        "fuzz": fuzz,
                    }),
                    &workspace_root,
                )
                .await;

                if result.success {
                    // Try to parse the content as JSON for nice structured output
                    if let Ok(v) = serde_json::from_str::<Value>(&result.content) {
                        JsonRpcResponse::success(req.id, v)
                    } else {
                        JsonRpcResponse::success(req.id, serde_json::json!({ "result": result.content }))
                    }
                } else {
                    JsonRpcResponse::error(
                        req.id,
                        -32000,
                        result.error.unwrap_or_else(|| "applyDiff failed".into()),
                    )
                }
            }

            "listDiff" => {
                let workspace_root = workspace_root(&req.params);
                let result = crate::tools::diff_ops::tool_list_diff(
                    Value::Null,
                    &workspace_root,
                )
                .await;

                if result.success {
                    if let Ok(v) = serde_json::from_str::<Value>(&result.content) {
                        JsonRpcResponse::success(req.id, v)
                    } else {
                        JsonRpcResponse::success(req.id, serde_json::json!({ "files": [] }))
                    }
                } else {
                    JsonRpcResponse::error(
                        req.id,
                        -32000,
                        result.error.unwrap_or_else(|| "listDiff failed".into()),
                    )
                }
            }

            "getFileDiff" => {
                let workspace_root = workspace_root(&req.params);
                let path = match require_string_param(&req.id, &req.params, "path") {
                    Ok(p) => p,
                    Err(e) => return *e,
                };
                let result = crate::tools::diff_ops::tool_get_file_diff(
                    serde_json::json!({ "path": path }),
                    &workspace_root,
                )
                .await;

                if result.success {
                    if let Ok(v) = serde_json::from_str::<Value>(&result.content) {
                        JsonRpcResponse::success(req.id, v)
                    } else {
                        JsonRpcResponse::success(req.id, serde_json::json!({ "path": path, "patch": "" }))
                    }
                } else {
                    JsonRpcResponse::error(
                        req.id,
                        -32000,
                        result.error.unwrap_or_else(|| "getFileDiff failed".into()),
                    )
                }
            }

            "shutdown" => {
                tracing::info!("Shutdown requested via RPC");
                JsonRpcResponse::success(req.id, serde_json::json!({"status": "shutting_down"}))
            }

            _ => JsonRpcResponse::error(
                req.id,
                -32601,
                format!("Method not found: {}", req.method),
            ),
        }
    }

    /// Apply a config update from the params. Extracted to keep handle_request lean.
    fn apply_config_update(
        &mut self,
        id: &Option<Value>,
        params: &Value,
    ) -> Result<JsonRpcResponse, Box<JsonRpcResponse>> {
        let mut config = self.agent.get_config().clone();

        if let Some(v) = params.get("provider").and_then(|v| v.as_str()) {
            config.provider = v.to_string();
        }
        if let Some(v) = params.get("apiKey").and_then(|v| v.as_str()) {
            let trimmed = v.trim();
            let is_placeholder =
                trimmed.is_empty() || trimmed == "••••••••" || trimmed.contains('•') || trimmed.contains('●');
            if !is_placeholder {
                config.api_key = trimmed.to_string();
            }
        }
        if let Some(v) = params.get("model").and_then(|v| v.as_str()) {
            config.model = v.to_string();
        }
        if let Some(v) = params.get("endpoint").and_then(|v| v.as_str()) {
            config.endpoint = v.to_string();
        }
        if let Some(v) = params.get("temperature").and_then(|v| v.as_f64()) {
            config.temperature = v as f32;
        }
        if let Some(v) = params.get("timeoutSeconds").and_then(|v| v.as_u64()) {
            config.timeout_seconds = v;
        }
        if let Some(v) = params.get("reasoning").and_then(|v| v.as_bool()) {
            config.reasoning = v;
        }
        if let Some(v) = params.get("reasoningEffort").and_then(|v| v.as_str()) {
            config.reasoning_effort = map_reasoning_effort(v);
        }
        if let Some(v) = params.get("shell").and_then(|v| v.as_str()) {
            config.shell = v.to_string();
        }
        if let Some(v) = params.get("maxToolIterations").and_then(|v| v.as_u64()) {
            config.max_tool_iterations = v as usize;
        }

        if let Err(e) = config.validate() {
            return Err(Box::new(JsonRpcResponse::error(
                id.clone(),
                -32602,
                format!("Config validation failed: {}", e),
            )));
        }

        let secret_store = OsSecretStore::new();
        if let Err(secure_err) = config.save_secure("config", &secret_store) {
            tracing::warn!(
                "OS credential store unavailable ({}); falling back to config.toml",
                secure_err
            );
            config.save("config").map_err(|e| {
                Box::new(JsonRpcResponse::error(
                    id.clone(),
                    -32000,
                    format!("Failed to save config: {}", e),
                ))
            })?;
        }

        self.agent
            .reconfigure(config)
            .map_err(|e| {
                Box::new(JsonRpcResponse::error(
                    id.clone(),
                    -32000,
                    format!("Failed to reconfigure agent: {}", e),
                ))
            })?;

        Ok(JsonRpcResponse::success(
            id.clone(),
            serde_json::json!({"status": "ok", "message": "設定已更新"}),
        ))
    }
}
