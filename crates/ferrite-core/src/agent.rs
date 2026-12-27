use anyhow::Result;
use ferrite_protocol::{
    ChatMessage, ChatRequest, ChatStreamChunk, ChatUsage, NativeToolCall, Role,
    ShadowSnapshotRecord, TokenTelemetrySummary, ToolGroup,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::{Arc, Mutex as StdMutex};
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::context;
use crate::edit_plan;
use crate::governor::TokenGovernor;
use crate::providers::{self, AiProvider};
use crate::rpc::StreamChunkSink;
use crate::session::{AgentSession, SessionInfo, SessionSnapshot};
use crate::storage::{BlobSlice, BlobStore, RevertReport, SessionDb, ShadowSnapshotStore};
use crate::telemetry::estimate_tokens;
use crate::tool_parser;
use crate::tools::{ToolEventSink, ToolName, ToolRegistry};

// Re-export for backward compatibility
pub use crate::context::{get_reasoning_prompt, get_system_prompt};
pub use crate::edit_plan::ValidationRunResult;

pub struct CodingAgent {
    provider: Box<dyn AiProvider>,
    config: Config,
    tool_registry: ToolRegistry,
    sessions: HashMap<String, AgentSession>,
    session_db: Option<SessionDb>,
    governor: TokenGovernor,
    blob_store: BlobStore,
    snapshot_store: ShadowSnapshotStore,
    /// Cached tool definitions as JSON values for native tool-call APIs.
    cached_native_tool_defs: Option<Arc<Vec<Value>>>,
    /// Cached tools prompt string: (use_native_tool_calls, prompt_text).
    cached_tools_prompt: Option<(bool, String)>,
    /// Session ids with unsaved changes — `save_sessions` only persists these.
    dirty_sessions: HashSet<String>,
}

impl CodingAgent {
    pub fn new_with_event_sink(
        config: Config,
        tool_event_sink: Option<ToolEventSink>,
    ) -> Result<Self> {
        let provider = providers::create_provider(&config)?;
        tracing::debug!("Initialized provider: {}", provider.name());

        let blob_store = BlobStore::default_store();
        let snapshot_store = ShadowSnapshotStore::default_store();
        let governor = TokenGovernor::for_context_limit(config.max_context_tokens);

        let mut tool_registry = match tool_event_sink {
            Some(event_sink) => ToolRegistry::with_event_sink(event_sink),
            None => ToolRegistry::new(),
        };
        tool_registry.set_shell_template(config.effective_shell().to_string());
        tool_registry.set_blob_store(blob_store.clone());
        tool_registry.set_snapshot_store(snapshot_store.clone());
        tool_registry.set_vision_config(
            config.ollama_endpoint.clone(),
            config.vision_model.clone(),
        );

        let session_db = match SessionDb::open_default() {
            Ok(db) => {
                let migrated = db.migrate_legacy_json_dir(&Self::legacy_sessions_dir());
                if migrated > 0 {
                    tracing::info!("Migrated {} legacy JSON session(s) into SQLite", migrated);
                }
                Some(db)
            }
            Err(err) => {
                tracing::warn!("Failed to open SQLite session store: {}", err);
                None
            }
        };

        let mut agent = Self {
            provider,
            config,
            tool_registry,
            sessions: HashMap::new(),
            session_db,
            governor,
            blob_store,
            snapshot_store,
            cached_native_tool_defs: None,
            cached_tools_prompt: None,
            dirty_sessions: HashSet::new(),
        };
        agent.load_sessions();
        Ok(agent)
    }

    // ── Session Persistence (SQLite primary) ───────────────────────────────

    fn legacy_sessions_dir() -> std::path::PathBuf {
        Config::config_dir().join("sessions")
    }

    /// Max age for a session before automatic cleanup (7 days).
    const SESSION_TTL_SECS: u64 = 7 * 24 * 3600;

    fn save_sessions(&mut self) {
        if self.dirty_sessions.is_empty() {
            return;
        }
        let dirty = std::mem::take(&mut self.dirty_sessions);
        let Some(ref db) = self.session_db else {
            return;
        };
        for id in &dirty {
            let Some(session) = self.sessions.get(id) else {
                continue;
            };
            let snapshot = SessionSnapshot::from_session(session);
            if let Err(e) = db.save_snapshot(&snapshot) {
                tracing::warn!("Failed to save session '{}' to SQLite: {}", session.id, e);
            }
        }
    }

    fn load_sessions(&mut self) {
        let Some(ref db) = self.session_db else {
            return;
        };
        match db.load_snapshots(Some(Self::SESSION_TTL_SECS)) {
            Ok(snapshots) => {
                let count = snapshots.len();
                for snapshot in snapshots {
                    self.sessions
                        .insert(snapshot.id.clone(), snapshot.into_session());
                }
                if count > 0 {
                    tracing::info!("Loaded {} session(s) from SQLite", count);
                }
            }
            Err(e) => tracing::warn!("Failed to load sessions from SQLite: {}", e),
        }
    }

    // ── Session Management ──────────────────────────────────────────────────

    pub fn create_session(&mut self, workspace_root: &str) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let base_prompt = if self.config.reasoning {
            get_reasoning_prompt()
        } else {
            get_system_prompt()
        };
        let tools_section = self.get_tools_prompt();
        let project_context = context::build_project_context(workspace_root);
        let system_prompt = format!(
            "{}\n\n{}\n\n{}",
            base_prompt, project_context, tools_section
        );
        let session = AgentSession::new(id.clone(), workspace_root.to_string(), system_prompt);
        self.sessions.insert(id.clone(), session);
        self.dirty_sessions.insert(id.clone());
        self.save_sessions();
        id
    }

    pub fn get_session(&self, id: &str) -> Option<&AgentSession> {
        self.sessions.get(id)
    }

    pub fn get_session_mut(&mut self, id: &str) -> Option<&mut AgentSession> {
        self.sessions.get_mut(id)
    }

    pub fn remove_session(&mut self, id: &str) -> bool {
        let removed = self.sessions.remove(id).is_some();
        if removed {
            if let Some(ref db) = self.session_db {
                let _ = db.delete_session(id);
            }
            self.dirty_sessions.remove(id);
        }
        removed
    }

    pub fn list_sessions(&self) -> Vec<SessionInfo> {
        let mut entries: Vec<(u64, String, String)> = self
            .sessions
            .iter()
            .map(|(id, s)| {
                let created_at = s
                    .metadata
                    .get("created_at")
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                (created_at, id.clone(), s.title.clone())
            })
            .collect();
        entries.sort_by_key(|(created_at, _, _)| *created_at);
        entries
            .into_iter()
            .map(|(_, id, title)| SessionInfo { id, title })
            .collect()
    }

    pub fn save_terminal_state(&mut self, id: &str, state: &str) -> bool {
        if let Some(session) = self.sessions.get_mut(id) {
            session
                .metadata
                .insert("terminalState".into(), state.to_string());
            self.dirty_sessions.insert(id.to_string());
            self.save_sessions();
            true
        } else {
            false
        }
    }

    pub fn rename_session(&mut self, id: &str, title: &str) -> bool {
        if let Some(session) = self.sessions.get_mut(id) {
            session.title = title.to_string();
            self.dirty_sessions.insert(id.to_string());
            self.save_sessions();
            true
        } else {
            false
        }
    }

    // ── Snapshots & Blobs ───────────────────────────────────────────────────

    pub fn list_snapshots(&self, workspace_root: &str) -> Result<Vec<ShadowSnapshotRecord>> {
        self.snapshot_store.list_snapshots(workspace_root)
    }

    pub fn revert_snapshot(&self, workspace_root: &str, tx_id: &str) -> Result<RevertReport> {
        self.snapshot_store
            .revert_transaction(workspace_root, tx_id)
    }

    pub fn read_blob(
        &self,
        blob_id: &str,
        start_line: usize,
        max_lines: usize,
    ) -> Result<BlobSlice> {
        self.blob_store.read_slice(blob_id, start_line, max_lines)
    }

    /// Lazily activate a tool group (`code`, `document`, `image`) and invalidate
    /// cached tool schemas so the next turn immediately receives the new tools.
    pub fn enable_tool_group(&mut self, group: ToolGroup) -> bool {
        let added = self.tool_registry.enable_group(group);
        if added {
            self.cached_native_tool_defs = None;
            self.cached_tools_prompt = None;
        }
        added
    }

    pub fn enabled_tool_groups(&self) -> Vec<ToolGroup> {
        self.tool_registry.enabled_groups().iter().copied().collect()
    }

    fn apply_enable_toolset_args(&mut self, args: &Value) -> String {
        let group_str = args["group"].as_str().unwrap_or("all").to_lowercase();
        let groups: Vec<ToolGroup> = match group_str.as_str() {
            "code" => vec![ToolGroup::Code],
            "document" | "doc" => vec![ToolGroup::Document],
            "image" | "img" => vec![ToolGroup::Image],
            "all" => vec![ToolGroup::Code, ToolGroup::Document, ToolGroup::Image],
            other => {
                return format!(
                    "Unknown toolset group '{}'. Supported: code, document, image, all.",
                    other
                );
            }
        };
        for g in &groups {
            self.enable_tool_group(*g);
        }
        let active_names: Vec<String> = self
            .tool_registry
            .get_active_definitions()
            .into_iter()
            .map(|t| t.name)
            .collect();
        format!(
            "Enabled toolset '{}'. Active tools ({}): {}",
            group_str,
            active_names.len(),
            active_names.join(", ")
        )
    }

    // ── Tool Execution Helpers ──────────────────────────────────────────────

    async fn execute_native_tool_calls(
        &mut self,
        session_id: &str,
        msg: &ChatMessage,
        workspace_root: &str,
    ) -> bool {
        let tool_calls = match msg.tool_calls.as_ref().filter(|tc| !tc.is_empty()) {
            Some(tc) => tc,
            None => return false,
        };

        {
            let Some(session) = self.sessions.get_mut(session_id) else {
                tracing::warn!("Session {} not found during native tool execution", session_id);
                return false;
            };
            session.add_native_assistant_message(msg.clone());
        }

        for tool_call in tool_calls {
            let tool_name = &tool_call.function.name;
            let tool_name_enum = match ToolName::from_str(tool_name) {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!("Unknown native tool '{}': {}", tool_name, e);
                    let error_output = format!(
                        "Error: Unknown tool '{}'. Available: read_file, write_file, replace_in_file, search_files, list_files, execute_command, create_project, compile, run_tests, apply_diff, list_diff, get_file_diff, read_blob.",
                        tool_name
                    );
                    if let Some(session) = self.sessions.get_mut(session_id) {
                        session.add_native_tool_result(&tool_call.id, &error_output);
                    }
                    continue;
                }
            };
            let args =
                serde_json::from_str(&tool_call.function.arguments).unwrap_or_else(|error| {
                    serde_json::json!({
                        "_tool_argument_error": format!("Invalid JSON arguments: {}", error)
                    })
                });
            let raw_output = if tool_name_enum == ToolName::EnableToolset {
                self.apply_enable_toolset_args(&args)
            } else {
                let result = self
                    .tool_registry
                    .execute(tool_name_enum, args, workspace_root)
                    .await;
                let text = if result.success {
                    result.content.clone()
                } else {
                    format!(
                        "Tool '{}' failed: {}",
                        tool_name,
                        result.error.clone().unwrap_or_default()
                    )
                };
                if let Some(session) = self.sessions.get_mut(session_id) {
                    session.telemetry.record_tool_output(
                        tool_name,
                        result.success,
                        &text,
                        result.stats.as_ref(),
                    );
                }
                text
            };

            // Offload oversized tool outputs to BlobStore (never offload read_blob itself).
            let governed_output = if tool_name_enum == ToolName::ReadBlob {
                raw_output
            } else {
                self.governor
                    .offload_tool_output(tool_name, &raw_output, &self.blob_store)
                    .0
            };

            let Some(session) = self.sessions.get_mut(session_id) else {
                tracing::warn!("Session {} lost during native tool execution", session_id);
                return false;
            };
            session.add_native_tool_result(&tool_call.id, &governed_output);
        }
        true
    }

    async fn execute_xml_tool_calls_if_any(
        &mut self,
        session_id: &str,
        response_text: &str,
        workspace_root: &str,
    ) -> bool {
        let tool_definitions = self.tool_registry.get_definitions();
        let tool_calls = tool_parser::extract_tool_calls_from(response_text, tool_definitions);

        let Some(tool_calls) = tool_calls else {
            return false;
        };

        {
            let Some(session) = self.sessions.get_mut(session_id) else {
                tracing::warn!("Session {} not found during XML tool execution", session_id);
                return false;
            };
            session.add_assistant_message(response_text);
        }

        for tc in &tool_calls {
            let tool_name_enum = match ToolName::from_str(&tc.name) {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!("Unknown XML tool '{}': {}", tc.name, e);
                    let error_msg = format!(
                        "Error: Unknown tool '{}'. Available: read_file, write_file, replace_in_file, search_files, list_files, execute_command, create_project, compile, run_tests, apply_diff, list_diff, get_file_diff, read_blob.",
                        tc.name
                    );
                    if let Some(session) = self.sessions.get_mut(session_id) {
                        session.add_tool_msg(&tc.name, &error_msg);
                    }
                    continue;
                }
            };
            let args: serde_json::Value =
                serde_json::from_str(&tc.arguments).unwrap_or(serde_json::Value::Null);
            let result = self
                .tool_registry
                .execute(tool_name_enum, args, workspace_root)
                .await;

            let mut governed_result = result.clone();
            if governed_result.success && tool_name_enum != ToolName::ReadBlob {
                governed_result.content = self
                    .governor
                    .offload_tool_output(&tc.name, &governed_result.content, &self.blob_store)
                    .0;
            }

            let Some(session) = self.sessions.get_mut(session_id) else {
                tracing::warn!("Session {} lost during XML tool execution", session_id);
                return false;
            };
            session.telemetry.record_tool_output(
                &tc.name,
                governed_result.success,
                if governed_result.success {
                    &governed_result.content
                } else {
                    governed_result.error.as_deref().unwrap_or("")
                },
                governed_result.stats.as_ref(),
            );
            session.add_assistant_message(&format!(
                "[Tool Call: {} with args: {}]",
                tc.name, tc.arguments
            ));
            if governed_result.success {
                session.add_tool_result(&tc.name, &governed_result);
            } else {
                let err_msg = format!(
                    "Tool '{}' failed: {}",
                    tc.name,
                    governed_result.error.unwrap_or_default()
                );
                session.add_tool_msg(&tc.name, &err_msg);
            }
        }
        true
    }

    // ── Chat API ────────────────────────────────────────────────────────────

    pub async fn chat_stream(
        &mut self,
        session_id: &str,
        user_message: &str,
        sink: StreamChunkSink,
    ) -> Result<AgentResponse> {
        self.chat_impl(
            session_id,
            user_message,
            Some(sink),
            true,
            CancellationToken::new(),
        )
        .await
    }

    pub async fn chat_stream_with_cancel(
        &mut self,
        session_id: &str,
        user_message: &str,
        sink: StreamChunkSink,
        cancel_token: CancellationToken,
    ) -> Result<AgentResponse> {
        self.chat_impl(session_id, user_message, Some(sink), true, cancel_token)
            .await
    }

    pub async fn chat(&mut self, session_id: &str, user_message: &str) -> Result<AgentResponse> {
        self.chat_impl(
            session_id,
            user_message,
            None,
            false,
            CancellationToken::new(),
        )
        .await
    }

    async fn chat_impl(
        &mut self,
        session_id: &str,
        user_message: &str,
        sink: Option<StreamChunkSink>,
        stream_mode: bool,
        cancel_token: CancellationToken,
    ) -> Result<AgentResponse> {
        let model = self.config.model.clone();
        let temperature = self.config.temperature;
        let reasoning = self.config.reasoning;
        let workspace_root = {
            let session = self
                .sessions
                .get_mut(session_id)
                .ok_or_else(|| anyhow::anyhow!("Session {} not found", session_id))?;
            let root = session.workspace_root.clone();
            session.add_user_message(user_message);
            root
        };
        self.dirty_sessions.insert(session_id.to_string());
        let use_native_tools = self.supports_native_tool_calls();

        let mut iteration = 0;
        let max_iterations = self.config.max_tool_iterations;

        let full_content;
        loop {
            if cancel_token.is_cancelled() {
                let msg = "[系統] 已取消生成。".to_string();
                if let Some(ref sink) = sink {
                    sink(serde_json::json!({ "content": msg.clone(), "done": true }));
                }
                full_content = msg;
                break;
            }

            if iteration >= max_iterations {
                let msg = "[系統] 已達到最大工具呼叫次數限制，請確認結果。".to_string();
                if let Some(ref sink) = sink {
                    sink(serde_json::json!({ "content": msg.clone(), "done": true }));
                }
                full_content = msg;
                break;
            }
            iteration += 1;

            // Refresh active native tools each iteration so `enable_toolset` takes effect immediately.
            let native_tools = self.native_tool_definitions();

            let raw_messages = {
                let session = self
                    .sessions
                    .get(session_id)
                    .ok_or_else(|| anyhow::anyhow!("Session {} not found", session_id))?;
                session.get_history()
            };

            // Pass through Token Governor (non-destructive pruning & budget compaction).
            let (messages, compile_report) = self.governor.compile_context(&raw_messages);
            if compile_report.tokens_saved > 0 {
                tracing::debug!(
                    "TokenGovernor saved ~{} tokens (collapsed={}, compacted={})",
                    compile_report.tokens_saved,
                    compile_report.collapsed_tool_outputs,
                    compile_report.compacted_messages
                );
            }

            let request = ChatRequest {
                model: model.clone(),
                messages,
                temperature,
                max_tokens: Some(16384),
                stream: stream_mode,
                reasoning,
                tools: use_native_tools.then(|| native_tools.as_ref().clone()),
            };

            let est_prompt_tokens: usize = request
                .messages
                .iter()
                .map(|m| estimate_tokens(&m.content))
                .sum();
            let provider_name = self.provider.name().to_string();

            if stream_mode {
                let sink = sink
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Stream sink missing in stream mode"))?
                    .clone();
                let collected = Arc::new(StdMutex::new(String::new()));
                let collected_reasoning = Arc::new(StdMutex::new(String::new()));
                let collected_tools: Arc<StdMutex<Option<Vec<NativeToolCall>>>> =
                    Arc::new(StdMutex::new(None));
                let stream_usage: Arc<StdMutex<Option<ChatUsage>>> = Arc::new(StdMutex::new(None));

                let collected_clone = Arc::clone(&collected);
                let reasoning_clone = Arc::clone(&collected_reasoning);
                let tools_clone = Arc::clone(&collected_tools);
                let usage_clone = Arc::clone(&stream_usage);
                let sink_for_callback = sink.clone();

                let stream_future = self.provider.chat_stream(
                    request,
                    Box::new(move |chunk: ChatStreamChunk| {
                        if let Some(usage) = chunk.usage {
                            if let Ok(mut u) = usage_clone.lock() {
                                *u = Some(usage);
                            }
                        }
                        if let Some(tools) = chunk.tool_calls {
                            if let Ok(mut t) = tools_clone.lock() {
                                *t = Some(tools);
                            }
                        }
                        if let Some(reasoning_piece) = &chunk.reasoning_content {
                            if let Ok(mut r) = reasoning_clone.lock() {
                                r.push_str(reasoning_piece);
                            }
                            sink_for_callback(serde_json::json!({
                                "reasoning": reasoning_piece.clone(),
                                "done": false
                            }));
                        }
                        if let Some(content) = &chunk.content {
                            if let Ok(mut s) = collected_clone.lock() {
                                s.push_str(content);
                            }
                            sink_for_callback(serde_json::json!({
                                "content": content.clone(),
                                "done": false
                            }));
                        }
                    }),
                );

                // Immediate abort if cancel_token triggers mid-stream!
                let stream_res = tokio::select! {
                    _ = cancel_token.cancelled() => {
                        let msg = "[系統] 已取消生成。".to_string();
                        sink(serde_json::json!({ "content": msg.clone(), "done": true }));
                        full_content = msg;
                        break;
                    }
                    res = stream_future => res,
                };
                stream_res?;

                let collected_str = collected.lock().map(|s| s.clone()).unwrap_or_default();
                let reasoning_str = collected_reasoning
                    .lock()
                    .ok()
                    .map(|s| s.clone())
                    .filter(|s| !s.is_empty());
                let assembled_tools = collected_tools.lock().ok().and_then(|t| t.clone());
                let captured_usage = stream_usage.lock().ok().and_then(|u| u.clone());

                self.record_turn_usage(
                    session_id,
                    &provider_name,
                    &model,
                    captured_usage.as_ref(),
                    est_prompt_tokens,
                    &collected_str,
                );

                let assistant_msg = ChatMessage {
                    role: Role::Assistant,
                    content: collected_str.clone(),
                    blocks: Vec::new(),
                    reasoning_content: reasoning_str,
                    tool_call_id: None,
                    name: None,
                    tool_calls: assembled_tools,
                };

                if self
                    .execute_native_tool_calls(session_id, &assistant_msg, &workspace_root)
                    .await
                {
                    sink(serde_json::json!({ "content": null, "done": true }));
                    continue;
                }

                if self
                    .execute_xml_tool_calls_if_any(session_id, &collected_str, &workspace_root)
                    .await
                {
                    sink(serde_json::json!({ "content": null, "done": true }));
                    continue;
                }

                sink(serde_json::json!({ "content": null, "done": true }));
                {
                    let session = self
                        .sessions
                        .get_mut(session_id)
                        .ok_or_else(|| anyhow::anyhow!("Session {} not found", session_id))?;
                    session.add_assistant_message(&collected_str);
                }
                full_content = collected_str;
                break;
            } else {
                let chat_res = tokio::select! {
                    _ = cancel_token.cancelled() => {
                        full_content = "[系統] 已取消生成。".to_string();
                        break;
                    }
                    res = self.provider.chat(request) => res,
                };
                let response = chat_res?;
                let choice = response
                    .choices
                    .first()
                    .ok_or_else(|| anyhow::anyhow!("AI returned no choices in the response"))?;
                let msg = choice
                    .message
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("AI response has no message content"))?;

                self.record_turn_usage(
                    session_id,
                    &provider_name,
                    &model,
                    response.usage.as_ref(),
                    est_prompt_tokens,
                    &msg.content,
                );

                if self
                    .execute_native_tool_calls(session_id, msg, &workspace_root)
                    .await
                {
                    continue;
                }

                if self
                    .execute_xml_tool_calls_if_any(session_id, &msg.content, &workspace_root)
                    .await
                {
                    continue;
                }

                {
                    let session = self
                        .sessions
                        .get_mut(session_id)
                        .ok_or_else(|| anyhow::anyhow!("Session {} not found", session_id))?;
                    session.add_assistant_message(&msg.content);
                }
                full_content = msg.content.clone();
                break;
            }
        }

        self.save_sessions();
        Ok(AgentResponse {
            content: if full_content.is_empty() {
                "[系統] 未取得回應".to_string()
            } else {
                full_content
            },
            session_id: session_id.to_string(),
            model,
        })
    }

    // ── Tools / Prompt Caching ──────────────────────────────────────────────

    fn supports_native_tool_calls(&self) -> bool {
        self.provider.supports_native_tool_calls()
    }

    fn get_tools_prompt(&mut self) -> String {
        let use_native = self.supports_native_tool_calls();
        if let Some((ref cached_flag, ref cached)) = self.cached_tools_prompt {
            if *cached_flag == use_native {
                return cached.clone();
            }
        }
        let tools = self.tool_registry.get_active_definitions();
        let prompt = context::build_tools_prompt(&tools, use_native);
        self.cached_tools_prompt = Some((use_native, prompt.clone()));
        prompt
    }

    fn native_tool_definitions(&mut self) -> Arc<Vec<Value>> {
        if let Some(ref cached) = self.cached_native_tool_defs {
            return Arc::clone(cached);
        }

        let tools = self.tool_registry.get_active_definitions();
        let defs = context::build_native_tool_defs(&tools);

        let arc = Arc::new(defs);
        self.cached_native_tool_defs = Some(Arc::clone(&arc));
        arc
    }

    // ── Message History ─────────────────────────────────────────────────────

    pub fn get_session_messages(&self, id: &str) -> Vec<ChatMessage> {
        let messages: Vec<ChatMessage> = self
            .get_session(id)
            .map(|s| {
                s.messages
                    .iter()
                    .skip(1)
                    .filter(|msg| {
                        if msg.role == Role::Tool {
                            return false;
                        }
                        if msg.role == Role::Assistant {
                            let content = msg.content.trim();
                            if content.is_empty() {
                                return false;
                            }
                            if content.starts_with("[Tool Call:") {
                                return false;
                            }
                        }
                        !(msg.role == Role::User
                            && msg.content.trim().starts_with("[Tool result:"))
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let mut merged: Vec<ChatMessage> = Vec::new();
        for msg in messages {
            if let Some(last) = merged.last_mut() {
                if last.role == msg.role && msg.role == Role::Assistant {
                    last.content.push('\n');
                    last.content.push_str(&msg.content);
                    continue;
                }
            }
            merged.push(msg);
        }
        merged
    }

    // ── IDE Context ─────────────────────────────────────────────────────────

    pub fn set_session_ide_context(&mut self, session_id: &str, context: &Value) -> Result<()> {
        let session = self
            .get_session_mut(session_id)
            .ok_or_else(|| anyhow::anyhow!("Session {} not found", session_id))?;
        session
            .metadata
            .insert("ide_context".into(), serde_json::to_string(context)?);
        self.dirty_sessions.insert(session_id.to_string());
        Ok(())
    }

    fn get_session_ide_context_text(&self, session_id: &str) -> Option<String> {
        let session = self.get_session(session_id)?;
        session.metadata.get("ide_context").cloned()
    }

    // ── Edit Plan ───────────────────────────────────────────────────────────

    pub async fn generate_edit_plan(
        &mut self,
        session_id: &str,
        goal: &str,
        ide_context: Option<Value>,
    ) -> Result<Value> {
        if self.get_session(session_id).is_none() {
            anyhow::bail!("Session {} not found", session_id);
        }

        if let Some(ctx) = ide_context.as_ref() {
            self.set_session_ide_context(session_id, ctx)?;
        }

        let ide_context_text = self
            .get_session_ide_context_text(session_id)
            .unwrap_or_else(|| "{}".to_string());

        edit_plan::generate_edit_plan(
            self.provider.as_ref(),
            &self.config.model,
            self.config.reasoning,
            goal,
            &ide_context_text,
        )
        .await
    }

    pub async fn run_validation_commands(
        &self,
        workspace_root: &str,
        commands: &[String],
    ) -> Vec<ValidationRunResult> {
        edit_plan::run_validation_commands(&self.tool_registry, workspace_root, commands).await
    }

    // ── Reconfigure ─────────────────────────────────────────────────────────

    pub fn reconfigure(&mut self, config: Config) -> Result<()> {
        self.tool_registry
            .set_shell_template(config.effective_shell().to_string());
        self.tool_registry.set_vision_config(
            config.ollama_endpoint.clone(),
            config.vision_model.clone(),
        );
        self.provider = providers::create_provider(&config)?;
        self.governor = TokenGovernor::for_context_limit(config.max_context_tokens);
        self.config = config;
        self.cached_native_tool_defs = None;
        self.cached_tools_prompt = None;
        Ok(())
    }

    pub fn get_config(&self) -> &Config {
        &self.config
    }

    // ── Token Telemetry ─────────────────────────────────────────────────────

    fn record_turn_usage(
        &mut self,
        session_id: &str,
        provider: &str,
        model: &str,
        usage: Option<&ChatUsage>,
        est_prompt_tokens: usize,
        completion_text: &str,
    ) {
        let Some(session) = self.sessions.get_mut(session_id) else {
            return;
        };
        if let Some(u) = usage {
            session.telemetry.record_usage(provider, model, u);
        } else {
            let est_completion = estimate_tokens(completion_text);
            session.telemetry.record_estimated_turn(
                provider,
                model,
                est_prompt_tokens,
                est_completion,
            );
        }
        self.dirty_sessions.insert(session_id.to_string());
    }

    pub fn get_session_telemetry(&self, session_id: &str) -> Option<TokenTelemetrySummary> {
        self.sessions
            .get(session_id)
            .map(|s| s.telemetry.summary())
    }
}

// ── Response Types ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResponse {
    pub content: String,
    pub session_id: String,
    pub model: String,
}
