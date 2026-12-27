pub mod agent;
pub mod benchmark;
pub mod config;
pub mod context;
pub mod edit_plan;
pub mod governor;
pub mod providers;
pub mod rpc;
pub mod session;
pub mod storage;
pub mod telemetry;
pub mod tool_parser;
pub mod tools;

// Re-export protocol & core types for ergonomics
pub use agent::{AgentResponse, CodingAgent};
pub use benchmark::{run_token_benchmark_suite, BenchmarkCaseResult, BenchmarkSuiteReport};
pub use config::Config;
pub use context::{
    build_native_tool_defs, build_project_context, build_tools_prompt, get_reasoning_prompt,
    get_system_prompt,
};
pub use edit_plan::{generate_edit_plan, run_validation_commands, ValidationRunResult};
pub use ferrite_protocol::{
    BlobHandle, ChatChoice, ChatDelta, ChatMessage, ChatRequest, ChatResponse, ChatStreamChunk,
    ChatUsage, ContentBlock, ContextCompileReport, JsonRpcError, JsonRpcRequest, JsonRpcResponse,
    NativeFunctionCall, NativeToolCall, PromptTokensDetails, Role, SessionInfo,
    ShadowSnapshotRecord, SnapshotFileEntry, TokenTelemetrySummary, ToolDefinition, ToolEvent,
    ToolGroup, ToolOutputMetric, ToolOutputStats, ToolResult, TurnUsageRecord,
};
pub use governor::{TokenGovernor, TokenGovernorConfig};
pub use providers::{AiProvider, StreamCallback};
pub use rpc::{map_reasoning_effort, CancelHandle, RpcHandler};
pub use session::{AgentSession, SessionSnapshot};
pub use storage::{
    BlobSlice, BlobStore, MemorySecretStore, OsSecretStore, RevertReport, SecretStore, SessionDb,
    ShadowSnapshotStore,
};
pub use telemetry::{estimate_tokens, estimate_turn_cost_usd, SessionTelemetry};
pub use tool_parser::{extract_tool_calls_from, ToolCallRequest};
pub use tools::{ToolEventSink, ToolName, ToolRegistry};
