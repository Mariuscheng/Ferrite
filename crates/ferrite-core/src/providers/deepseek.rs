use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::StreamExt;
use reqwest::{header::HeaderMap, Client};
use serde_json::Value;
use std::collections::BTreeMap;

use super::openai_compat;
use super::{
    AiProvider, ChatRequest, ChatResponse, ChatStreamChunk, ChatUsage, NativeFunctionCall,
    NativeToolCall, StreamCallback,
};
use crate::config::Config;

pub struct DeepSeekProvider {
    client: Client,
    api_key: String,
    endpoint: String,
    model: String,
}

impl DeepSeekProvider {
    pub fn new(config: &Config) -> Result<Self> {
        let client = openai_compat::build_http_client(config.timeout())?;
        // DeepSeek uses /v1/chat/completions path
        let api_url = openai_compat::normalize_chat_url(&config.endpoint, true);

        Ok(Self {
            client,
            api_key: config.api_key.clone(),
            endpoint: api_url,
            model: config.model.clone(),
        })
    }
}

#[derive(Debug, Default)]
struct PartialToolCall {
    id: String,
    kind: String,
    name: String,
    arguments: String,
}

/// Stateful accumulator for OpenAI/DeepSeek SSE streams.
///
/// Reassembles fragmented `delta.tool_calls`, captures `delta.reasoning_content`
/// (DeepSeek Reasoner), and preserves the trailing `usage` block (including
/// `prompt_cache_hit_tokens`).
#[derive(Debug, Default)]
pub struct DeepSeekSseAccumulator {
    tool_calls: BTreeMap<usize, PartialToolCall>,
    final_usage: Option<ChatUsage>,
    last_finish_reason: Option<String>,
}

impl DeepSeekSseAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a single trimmed SSE line. Returns `Ok(Some(chunk))` to emit a chunk,
    /// `Ok(None)` to skip comments/empty lines, or `Err(true)` when `[DONE]` is reached.
    pub fn feed_line(&mut self, line: &str) -> Result<Option<ChatStreamChunk>, bool> {
        let line = line.trim();
        if line.is_empty() || line.starts_with(':') {
            return Ok(None);
        }
        if line == "data: [DONE]" || line == "[DONE]" {
            return Err(true);
        }

        let Some(data) = line.strip_prefix("data: ") else {
            return Ok(None);
        };

        let Ok(parsed) = serde_json::from_str::<Value>(data) else {
            return Ok(None);
        };

        if let Some(usage_val) = parsed.get("usage").filter(|u| !u.is_null()) {
            if let Ok(parsed_usage) = serde_json::from_value::<ChatUsage>(usage_val.clone()) {
                self.final_usage = Some(parsed_usage);
            }
        }

        let Some(first) = parsed
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
        else {
            return Ok(None);
        };

        let delta = first.get("delta");
        let content = delta
            .and_then(|d| d.get("content"))
            .and_then(|c| c.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let reasoning_content = delta
            .and_then(|d| d.get("reasoning_content"))
            .and_then(|c| c.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let finish_reason = first
            .get("finish_reason")
            .and_then(|r| r.as_str())
            .map(|s| s.to_string());

        if let Some(ref reason) = finish_reason {
            self.last_finish_reason = Some(reason.clone());
        }

        if let Some(tc_deltas) = delta
            .and_then(|d| d.get("tool_calls"))
            .and_then(|v| v.as_array())
        {
            for tc_delta in tc_deltas {
                let idx = tc_delta
                    .get("index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                let entry = self.tool_calls.entry(idx).or_default();
                if let Some(id) = tc_delta.get("id").and_then(|v| v.as_str()) {
                    entry.id.push_str(id);
                }
                if let Some(kind) = tc_delta.get("type").and_then(|v| v.as_str()) {
                    if !kind.is_empty() {
                        entry.kind = kind.to_string();
                    }
                }
                if let Some(func) = tc_delta.get("function") {
                    if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                        entry.name.push_str(name);
                    }
                    if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                        entry.arguments.push_str(args);
                    }
                }
            }
        }

        if content.is_some() || reasoning_content.is_some() {
            return Ok(Some(ChatStreamChunk {
                content,
                reasoning_content,
                tool_calls: None,
                finish_reason,
                usage: None,
            }));
        }

        Ok(None)
    }

    /// Produce the final terminating chunk carrying assembled tool_calls and usage.
    pub fn finalize(&mut self) -> ChatStreamChunk {
        let assembled_tools: Vec<NativeToolCall> = std::mem::take(&mut self.tool_calls)
            .into_values()
            .filter(|tc| !tc.name.is_empty())
            .enumerate()
            .map(|(idx, tc)| NativeToolCall {
                id: if tc.id.is_empty() {
                    format!("call_stream_{}", idx)
                } else {
                    tc.id
                },
                kind: if tc.kind.is_empty() {
                    "function".to_string()
                } else {
                    tc.kind
                },
                function: NativeFunctionCall {
                    name: tc.name,
                    arguments: if tc.arguments.is_empty() {
                        "{}".to_string()
                    } else {
                        tc.arguments
                    },
                },
            })
            .collect();

        ChatStreamChunk {
            content: None,
            reasoning_content: None,
            tool_calls: (!assembled_tools.is_empty()).then_some(assembled_tools),
            finish_reason: self
                .last_finish_reason
                .take()
                .or_else(|| Some("stop".to_string())),
            usage: self.final_usage.take(),
        }
    }
}

#[async_trait]
impl AiProvider for DeepSeekProvider {
    fn name(&self) -> &str {
        "deepseek"
    }

    fn client(&self) -> &Client {
        &self.client
    }

    fn chat_url(&self) -> String {
        self.endpoint.clone()
    }

    fn build_headers(&self) -> HeaderMap {
        openai_compat::build_openai_headers(&self.api_key)
    }

    fn build_body(&self, request: &ChatRequest) -> Value {
        // DeepSeek requires null content for assistant messages with tool_calls.
        let mut body = openai_compat::build_openai_body(&self.model, request, true);
        if request.stream {
            body["stream_options"] = serde_json::json!({ "include_usage": true });
        }
        body
    }

    fn parse_response(&self, body: &str) -> Result<ChatResponse> {
        openai_compat::parse_openai_response(body, self.name())
    }

    fn supports_native_tool_calls(&self) -> bool {
        true
    }

    /// DeepSeek real HTTP SSE streaming with native tool_calls, reasoning_content,
    /// and `stream_options.include_usage` (for Context Cache hit telemetry).
    async fn chat_stream(&self, mut request: ChatRequest, on_chunk: StreamCallback) -> Result<()> {
        request.stream = true;
        let body = self.build_body(&request);
        let headers = self.build_headers();

        let resp = self
            .client()
            .post(&self.endpoint)
            .headers(headers)
            .json(&body)
            .send()
            .await
            .with_context(|| "Failed to send streaming request to DeepSeek")?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("DeepSeek API error ({}): {}", status.as_u16(), text);
        }

        let mut stream = resp.bytes_stream();
        let mut buffer = String::new();
        let mut acc = DeepSeekSseAccumulator::new();

        while let Some(chunk_result) = stream.next().await {
            let chunk = chunk_result.with_context(|| "Failed to read stream chunk")?;
            buffer.push_str(&String::from_utf8_lossy(&chunk));

            while let Some(line_end) = buffer.find('\n') {
                let line = buffer[..line_end].to_string();
                buffer = buffer[line_end + 1..].to_string();

                match acc.feed_line(&line) {
                    Ok(Some(stream_chunk)) => on_chunk(stream_chunk),
                    Ok(None) => {}
                    Err(true) => {
                        on_chunk(acc.finalize());
                        return Ok(());
                    }
                    Err(false) => {}
                }
            }
        }

        // Flush any trailing buffered line without newline
        if !buffer.trim().is_empty() {
            if let Ok(Some(stream_chunk)) = acc.feed_line(&buffer) {
                on_chunk(stream_chunk);
            }
        }

        on_chunk(acc.finalize());
        Ok(())
    }
}
