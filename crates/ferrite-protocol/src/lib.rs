use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Multimodal Content Blocks & Chat Protocol Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// Structured multimodal content block attached to a chat message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        mime_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data_base64: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Document {
        path: String,
        format: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    BlobRef {
        blob_id: String,
        preview: String,
        raw_bytes: usize,
        raw_lines: usize,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable_string",
        serialize_with = "serialize_nullable_string"
    )]
    pub content: String,
    /// Optional structured multimodal blocks (images, documents, blob refs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<ContentBlock>,
    /// Reasoning trace emitted by reasoning models (e.g. DeepSeek R1 / Reasoner).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<NativeToolCall>>,
}

impl ChatMessage {
    /// Construct a plain text message with empty multimodal blocks.
    pub fn text(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            blocks: Vec::new(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
        }
    }

    /// Construct a user message with text and multimodal blocks (e.g. images for Ollama VLM).
    pub fn multimodal(role: Role, content: impl Into<String>, blocks: Vec<ContentBlock>) -> Self {
        Self {
            role,
            content: content.into(),
            blocks,
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: NativeFunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeFunctionCall {
    pub name: String,
    pub arguments: String,
}

fn deserialize_nullable_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn serialize_nullable_string<S>(value: &str, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    if value.is_empty() {
        serializer.serialize_none()
    } else {
        serializer.serialize_str(value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub temperature: f32,
    pub max_tokens: Option<usize>,
    pub stream: bool,
    pub reasoning: bool,
    pub tools: Option<Vec<Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatChoice {
    pub index: usize,
    pub message: Option<ChatMessage>,
    pub delta: Option<ChatDelta>,
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatDelta {
    pub role: Option<String>,
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
}

/// OpenAI-compatible nested prompt token details (e.g. `cached_tokens`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PromptTokensDetails {
    #[serde(default)]
    pub cached_tokens: usize,
}

/// Token usage reported by an AI provider, including DeepSeek Context Cache fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatUsage {
    #[serde(default)]
    pub prompt_tokens: usize,
    #[serde(default)]
    pub completion_tokens: usize,
    #[serde(default)]
    pub total_tokens: usize,
    /// DeepSeek Context Caching on Disk: input tokens served from cache.
    #[serde(default)]
    pub prompt_cache_hit_tokens: usize,
    /// DeepSeek Context Caching on Disk: uncached input tokens.
    #[serde(default)]
    pub prompt_cache_miss_tokens: usize,
    /// OpenAI-compatible cached token breakdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
}

impl ChatUsage {
    /// Return cached prompt tokens across DeepSeek and OpenAI-compatible schemas.
    pub fn effective_cached_tokens(&self) -> usize {
        if self.prompt_cache_hit_tokens > 0 {
            return self.prompt_cache_hit_tokens;
        }
        self.prompt_tokens_details
            .as_ref()
            .map(|d| d.cached_tokens)
            .unwrap_or(0)
    }

    /// Return total tokens, computing `prompt + completion` when provider omits `total_tokens`.
    pub fn effective_total_tokens(&self) -> usize {
        if self.total_tokens > 0 {
            self.total_tokens
        } else {
            self.prompt_tokens.saturating_add(self.completion_tokens)
        }
    }

    /// Fraction of prompt tokens served from cache in `[0.0, 1.0]`.
    pub fn cache_hit_ratio(&self) -> f64 {
        if self.prompt_tokens == 0 {
            return 0.0;
        }
        (self.effective_cached_tokens() as f64 / self.prompt_tokens as f64).clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    pub id: String,
    pub object: String,
    pub created: u64,
    pub model: String,
    pub choices: Vec<ChatChoice>,
    pub usage: Option<ChatUsage>,
}

/// A single chunk from a streaming chat completion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatStreamChunk {
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<NativeToolCall>>,
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ChatUsage>,
}

// ---------------------------------------------------------------------------
// Tool Protocol Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success: Option<bool>,
}

impl ToolEvent {
    pub fn command_started(tool: &str, command: &str) -> Self {
        Self {
            event_type: "toolStart".to_string(),
            tool: tool.to_string(),
            command: Some(command.to_string()),
            stream: None,
            output: None,
            exit_code: None,
            success: None,
        }
    }

    pub fn output(tool: &str, stream: &str, output: String) -> Self {
        Self {
            event_type: "toolOutput".to_string(),
            tool: tool.to_string(),
            command: None,
            stream: Some(stream.to_string()),
            output: Some(output),
            exit_code: None,
            success: None,
        }
    }

    pub fn completed(tool: &str, exit_code: i32, success: bool, output: Option<String>) -> Self {
        Self {
            event_type: "toolComplete".to_string(),
            tool: tool.to_string(),
            command: None,
            stream: None,
            output,
            exit_code: Some(exit_code),
            success: Some(success),
        }
    }
}

/// Logical toolset groups for lazy on-demand schema loading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolGroup {
    Core,
    Code,
    Document,
    Image,
}

impl ToolGroup {
    pub fn as_str(&self) -> &'static str {
        match self {
            ToolGroup::Core => "core",
            ToolGroup::Code => "code",
            ToolGroup::Document => "document",
            ToolGroup::Image => "image",
        }
    }
}

/// Represents a tool that the AI agent can use.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Optional size/truncation stats attached to a tool result for telemetry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolOutputStats {
    pub raw_bytes: usize,
    pub raw_lines: usize,
    pub emitted_bytes: usize,
    pub emitted_lines: usize,
    pub truncated: bool,
}

/// Result of executing a tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub success: bool,
    pub content: String,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<ToolOutputStats>,
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            success: true,
            content: content.into(),
            error: None,
            stats: None,
        }
    }

    pub fn ok_with_stats(content: impl Into<String>, stats: ToolOutputStats) -> Self {
        Self {
            success: true,
            content: content.into(),
            error: None,
            stats: Some(stats),
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            success: false,
            content: String::new(),
            error: Some(error.into()),
            stats: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Storage, Snapshot & Token Governor Report Types
// ---------------------------------------------------------------------------

/// Metadata for a stored blob in the local content-addressable blob store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobHandle {
    pub blob_id: String,
    pub raw_bytes: usize,
    pub raw_lines: usize,
}

/// A single file entry inside a shadow snapshot transaction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotFileEntry {
    pub rel_path: String,
    pub existed_before: bool,
    pub backup_rel_path: Option<String>,
    pub sha256_before: Option<String>,
}

/// Metadata for an atomic workspace snapshot transaction stored in AppData.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShadowSnapshotRecord {
    pub tx_id: String,
    pub timestamp_ms: u64,
    pub workspace_root: String,
    pub tool: String,
    pub summary: String,
    pub files: Vec<SnapshotFileEntry>,
}

/// Report emitted by `TokenGovernor::compile_context` describing token savings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextCompileReport {
    pub raw_estimated_tokens: usize,
    pub compiled_estimated_tokens: usize,
    pub tokens_saved: usize,
    pub collapsed_tool_outputs: usize,
    pub compacted_messages: usize,
}

// ---------------------------------------------------------------------------
// Session & Telemetry Types
// ---------------------------------------------------------------------------

/// Lightweight session info for listing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
}

/// Single LLM API call telemetry record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnUsageRecord {
    pub timestamp_ms: u64,
    pub provider: String,
    pub model: String,
    pub prompt_tokens: usize,
    pub cached_tokens: usize,
    pub completion_tokens: usize,
    pub total_tokens: usize,
    pub estimated: bool,
    pub estimated_cost_usd: f64,
}

/// Single tool invocation output size record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutputMetric {
    pub timestamp_ms: u64,
    pub tool: String,
    pub success: bool,
    pub raw_bytes: usize,
    pub raw_lines: usize,
    pub emitted_bytes: usize,
    pub emitted_lines: usize,
    pub truncated: bool,
}

/// Aggregated token & tool efficiency metrics for a session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenTelemetrySummary {
    pub total_requests: usize,
    pub total_prompt_tokens: usize,
    pub total_cached_tokens: usize,
    pub total_completion_tokens: usize,
    pub total_tokens: usize,
    pub cache_hit_rate: f64,
    pub estimated_cost_usd: f64,
    pub total_tool_calls: usize,
    pub truncated_tool_calls: usize,
    pub raw_tool_bytes: usize,
    pub emitted_tool_bytes: usize,
    pub bytes_saved_by_truncation: usize,
}

// ---------------------------------------------------------------------------
// JSON-RPC 2.0 Types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jsonrpc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcResponse {
    pub fn success(id: Option<Value>, result: Value) -> Self {
        Self {
            jsonrpc: Some("2.0".into()),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn error(id: Option<Value>, code: i64, message: String) -> Self {
        Self {
            jsonrpc: Some("2.0".into()),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message,
                data: None,
            }),
        }
    }
}
