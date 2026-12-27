use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::StreamExt;
use reqwest::{header::HeaderMap, Client};
use serde_json::Value;

use super::{
    AiProvider, ChatChoice, ChatMessage, ChatRequest, ChatResponse, ChatStreamChunk, ChatUsage,
    NativeFunctionCall, NativeToolCall, Role, StreamCallback,
};
use crate::config::Config;
use ferrite_protocol::ContentBlock;

pub struct OllamaProvider {
    client: Client,
    endpoint: String,
    model: String,
}

impl OllamaProvider {
    pub fn new(config: &Config) -> Result<Self> {
        let client = Client::builder()
            .timeout(config.timeout())
            .build()
            .context("Failed to build HTTP client")?;

        let endpoint = if config.endpoint.ends_with('/') {
            config.endpoint.clone()
        } else {
            format!("{}/", config.endpoint)
        };

        Ok(Self {
            client,
            endpoint,
            model: config.model.clone(),
        })
    }

    /// Parse Ollama's `message.tool_calls` array into standard `NativeToolCall`s.
    pub fn parse_ollama_tool_calls(message_val: &Value) -> Option<Vec<NativeToolCall>> {
        let arr = message_val.get("tool_calls")?.as_array()?;
        if arr.is_empty() {
            return None;
        }
        let calls: Vec<NativeToolCall> = arr
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let func = item.get("function")?;
                let name = func.get("name")?.as_str()?.to_string();
                let args_val = func.get("arguments").cloned().unwrap_or(Value::Object(Default::default()));
                let arguments = match args_val {
                    Value::String(s) => s,
                    other => serde_json::to_string(&other).unwrap_or_else(|_| "{}".to_string()),
                };
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("ollama_call_{}", idx));
                Some(NativeToolCall {
                    id,
                    kind: "function".to_string(),
                    function: NativeFunctionCall { name, arguments },
                })
            })
            .collect();

        (!calls.is_empty()).then_some(calls)
    }

    /// Parse a single NDJSON line from Ollama `/api/chat` streaming output.
    pub fn parse_ndjson_line(line: &str) -> Option<(ChatStreamChunk, bool)> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let v: Value = serde_json::from_str(trimmed).ok()?;
        let done = v.get("done").and_then(|d| d.as_bool()).unwrap_or(false);

        let message = v.get("message");
        let content = message
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let tool_calls = message.and_then(Self::parse_ollama_tool_calls);

        let usage = if done {
            let prompt_tokens = v
                .get("prompt_eval_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let completion_tokens = v
                .get("eval_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            Some(ChatUsage {
                prompt_tokens,
                completion_tokens,
                total_tokens: prompt_tokens.saturating_add(completion_tokens),
                ..Default::default()
            })
        } else {
            None
        };

        let finish_reason = if done {
            v.get("done_reason")
                .and_then(|r| r.as_str())
                .map(|s| s.to_string())
                .or_else(|| Some("stop".to_string()))
        } else {
            None
        };

        Some((
            ChatStreamChunk {
                content,
                reasoning_content: None,
                tool_calls,
                finish_reason,
                usage,
            },
            done,
        ))
    }
}

#[async_trait]
impl AiProvider for OllamaProvider {
    fn name(&self) -> &str {
        "ollama"
    }

    fn client(&self) -> &Client {
        &self.client
    }

    fn chat_url(&self) -> String {
        format!("{}api/chat", self.endpoint)
    }

    fn build_headers(&self) -> HeaderMap {
        use reqwest::header::{HeaderValue, CONTENT_TYPE};

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers
    }

    fn build_body(&self, request: &ChatRequest) -> Value {
        let messages: Vec<Value> = request
            .messages
            .iter()
            .map(|m| {
                let mut obj = serde_json::json!({
                    "role": m.role,
                    "content": m.content,
                });
                if let Some(ref tci) = m.tool_call_id {
                    obj["tool_call_id"] = serde_json::json!(tci);
                }
                if let Some(ref n) = m.name {
                    obj["name"] = serde_json::json!(n);
                }
                if let Some(ref tool_calls) = m.tool_calls {
                    // Ollama expects function.arguments as a JSON object when echoed back.
                    let mapped: Vec<Value> = tool_calls
                        .iter()
                        .map(|tc| {
                            let parsed_args: Value = serde_json::from_str(&tc.function.arguments)
                                .unwrap_or_else(|_| Value::Object(Default::default()));
                            serde_json::json!({
                                "id": tc.id,
                                "type": tc.kind,
                                "function": {
                                    "name": tc.function.name,
                                    "arguments": parsed_args,
                                }
                            })
                        })
                        .collect();
                    obj["tool_calls"] = Value::Array(mapped);
                }

                // Multimodal image blocks for Ollama VLMs (e.g. qwen2.5vl / gemma3 / minicpm-v).
                let images: Vec<&str> = m
                    .blocks
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Image {
                            data_base64: Some(data),
                            ..
                        } => Some(data.as_str()),
                        _ => None,
                    })
                    .collect();
                if !images.is_empty() {
                    obj["images"] = serde_json::json!(images);
                }

                obj
            })
            .collect();

        let mut body = serde_json::json!({
            "model": self.model,
            "messages": messages,
            "stream": request.stream,
        });

        if let Some(tools) = &request.tools {
            body["tools"] = serde_json::json!(tools);
        }

        if let Some(options) = request.max_tokens {
            body["options"] = serde_json::json!({
                "num_predict": options,
                "temperature": request.temperature,
            });
        }

        body
    }

    fn parse_response(&self, body: &str) -> Result<ChatResponse> {
        let v: Value = serde_json::from_str(body)
            .with_context(|| format!("Failed to parse Ollama response: {}", body))?;

        let content = v["message"]["content"].as_str().unwrap_or("");
        let tool_calls = Self::parse_ollama_tool_calls(&v["message"]);

        let choice = ChatChoice {
            index: 0,
            message: Some(ChatMessage {
                role: Role::Assistant,
                content: content.to_string(),
                blocks: Vec::new(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls,
            }),
            delta: None,
            finish_reason: v
                .get("done_reason")
                .and_then(|r| r.as_str())
                .map(|s| s.to_string())
                .or_else(|| Some("stop".to_string())),
        };

        let prompt_tokens = v
            .get("prompt_eval_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let completion_tokens = v
            .get("eval_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;

        let usage = Some(ChatUsage {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens.saturating_add(completion_tokens),
            ..Default::default()
        });

        Ok(ChatResponse {
            id: uuid::Uuid::new_v4().to_string(),
            object: "chat.completion".to_string(),
            created: 0,
            model: v["model"].as_str().unwrap_or(&self.model).to_string(),
            choices: vec![choice],
            usage,
        })
    }

    fn supports_native_tool_calls(&self) -> bool {
        true
    }

    /// Real NDJSON streaming over Ollama `/api/chat`.
    async fn chat_stream(&self, mut request: ChatRequest, on_chunk: StreamCallback) -> Result<()> {
        request.stream = true;
        let body = self.build_body(&request);
        let headers = self.build_headers();
        let url = self.chat_url();

        let resp = self
            .client()
            .post(&url)
            .headers(headers)
            .json(&body)
            .send()
            .await
            .with_context(|| "Failed to send streaming request to Ollama")?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("Ollama API error ({}): {}", status.as_u16(), text);
        }

        let mut stream = resp.bytes_stream();
        let mut buffer = String::new();
        let mut emitted_done = false;

        while let Some(chunk_result) = stream.next().await {
            let chunk = chunk_result.with_context(|| "Failed to read Ollama stream chunk")?;
            buffer.push_str(&String::from_utf8_lossy(&chunk));

            while let Some(line_end) = buffer.find('\n') {
                let line = buffer[..line_end].to_string();
                buffer = buffer[line_end + 1..].to_string();

                if let Some((parsed_chunk, done)) = Self::parse_ndjson_line(&line) {
                    on_chunk(parsed_chunk);
                    if done {
                        return Ok(());
                    }
                }
            }
        }

        if !buffer.trim().is_empty() {
            if let Some((parsed_chunk, done)) = Self::parse_ndjson_line(&buffer) {
                on_chunk(parsed_chunk);
                emitted_done = done;
            }
        }

        if !emitted_done {
            on_chunk(ChatStreamChunk {
                content: None,
                reasoning_content: None,
                tool_calls: None,
                finish_reason: Some("stop".to_string()),
                usage: None,
            });
        }

        Ok(())
    }
}
