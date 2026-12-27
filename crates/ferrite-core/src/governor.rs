use ferrite_protocol::{BlobHandle, ChatMessage, ContextCompileReport, Role};

use crate::storage::BlobStore;
use crate::telemetry::estimate_tokens;

/// Tunable thresholds for the Token Governor pipeline.
#[derive(Debug, Clone)]
pub struct TokenGovernorConfig {
    /// Context window ceiling for the active model.
    pub max_context_tokens: usize,
    /// Trigger rolling compaction when compiled context exceeds this fraction of `max_context_tokens`.
    pub compaction_trigger_ratio: f64,
    /// Number of most recent real user turns kept verbatim (including their tool outputs).
    pub keep_recent_user_turns: usize,
    /// Tool outputs larger than this many bytes are offloaded to `BlobStore`.
    pub blob_offload_bytes: usize,
    /// Tool outputs with more than this many lines are offloaded to `BlobStore`.
    pub blob_offload_lines: usize,
    /// Older tool outputs larger than this many bytes are collapsed to 1-line tombstones.
    pub collapse_tool_bytes: usize,
}

impl Default for TokenGovernorConfig {
    fn default() -> Self {
        Self {
            max_context_tokens: 128_000,
            compaction_trigger_ratio: 0.75,
            keep_recent_user_turns: 3,
            blob_offload_bytes: 4 * 1024,
            blob_offload_lines: 120,
            collapse_tool_bytes: 400,
        }
    }
}

/// Core Token Economy engine:
/// 1. Offloads oversized tool outputs to `BlobStore` with head/tail previews.
/// 2. Non-destructively collapses stale tool outputs to 1-line tombstones while
///    keeping the system prompt prefix byte-identical for DeepSeek Context Caching.
/// 3. Applies atomic token-budgeted rolling compaction when approaching context limits.
#[derive(Debug, Clone)]
pub struct TokenGovernor {
    config: TokenGovernorConfig,
}

impl TokenGovernor {
    pub fn new(config: TokenGovernorConfig) -> Self {
        Self { config }
    }

    pub fn for_context_limit(max_context_tokens: usize) -> Self {
        Self::new(TokenGovernorConfig {
            max_context_tokens: max_context_tokens.max(1024),
            ..Default::default()
        })
    }

    pub fn config(&self) -> &TokenGovernorConfig {
        &self.config
    }

    /// Offload a large tool output to `BlobStore` and return a compact inline
    /// preview referencing `@blob:<id>`. Small outputs pass through untouched.
    pub fn offload_tool_output(
        &self,
        tool_name: &str,
        raw_output: &str,
        blob_store: &BlobStore,
    ) -> (String, Option<BlobHandle>) {
        let raw_bytes = raw_output.len();
        let lines: Vec<&str> = raw_output.lines().collect();
        let raw_lines = lines.len();

        if raw_bytes <= self.config.blob_offload_bytes
            && raw_lines <= self.config.blob_offload_lines
        {
            return (raw_output.to_string(), None);
        }

        let Ok(handle) = blob_store.put(raw_output) else {
            return (raw_output.to_string(), None);
        };

        let head_count = 20usize.min(raw_lines);
        let tail_count = 10usize.min(raw_lines.saturating_sub(head_count));
        let omitted_lines = raw_lines.saturating_sub(head_count + tail_count);

        let mut preview = String::new();
        preview.push_str(&format!(
            "[Tool '{}' output stored as @blob:{} ({} bytes, {} lines). Showing head/tail preview.]\n",
            tool_name, handle.blob_id, handle.raw_bytes, handle.raw_lines
        ));
        for (i, line) in lines.iter().take(head_count).enumerate() {
            preview.push_str(&format!("{:>4} | {}\n", i + 1, clip_line(line, 240)));
        }
        if omitted_lines > 0 {
            preview.push_str(&format!(
                "... ({} lines omitted — call `read_blob` with blob_id=\"{}\" and start_line={} to inspect) ...\n",
                omitted_lines,
                handle.blob_id,
                head_count + 1
            ));
        }
        if tail_count > 0 {
            let tail_start = raw_lines - tail_count;
            for (i, line) in lines.iter().skip(tail_start).enumerate() {
                preview.push_str(&format!(
                    "{:>4} | {}\n",
                    tail_start + i + 1,
                    clip_line(line, 240)
                ));
            }
        }

        (preview, Some(handle))
    }

    /// Non-destructively compile session history into a token-efficient message
    /// slice ready to send to an AI provider.
    pub fn compile_context(
        &self,
        messages: &[ChatMessage],
    ) -> (Vec<ChatMessage>, ContextCompileReport) {
        let raw_estimated_tokens = estimate_messages_tokens(messages);
        if messages.len() <= 2 {
            return (
                messages.to_vec(),
                ContextCompileReport {
                    raw_estimated_tokens,
                    compiled_estimated_tokens: raw_estimated_tokens,
                    tokens_saved: 0,
                    collapsed_tool_outputs: 0,
                    compacted_messages: 0,
                },
            );
        }

        // Identify the start index of the protected recent tail (`keep_recent_user_turns`
        // real user messages from the end).
        let protected_start =
            find_recent_turn_boundary(messages, self.config.keep_recent_user_turns);

        let mut compiled = Vec::with_capacity(messages.len());
        let mut collapsed_tool_outputs = 0usize;

        for (idx, msg) in messages.iter().enumerate() {
            if idx == 0 {
                // System prompt at index 0 MUST stay byte-identical for DeepSeek Context Caching.
                compiled.push(msg.clone());
                continue;
            }

            if idx < protected_start && is_collapsible_tool_message(msg, self.config.collapse_tool_bytes) {
                let raw_bytes = msg.content.len();
                let raw_lines = msg.content.lines().count();
                let mut tombstone = msg.clone();
                tombstone.content = format!(
                    "[Collapsed prior tool output ({} bytes, {} lines) — re-read or use read_blob if needed]",
                    raw_bytes, raw_lines
                );
                compiled.push(tombstone);
                collapsed_tool_outputs += 1;
            } else {
                compiled.push(msg.clone());
            }
        }

        // Phase B: Token-budgeted rolling compaction if still above budget threshold.
        let trigger_budget =
            ((self.config.max_context_tokens as f64) * self.config.compaction_trigger_ratio)
                as usize;
        let mut compacted_messages = 0usize;

        if estimate_messages_tokens(&compiled) > trigger_budget && protected_start > 1 {
            let middle_slice = &compiled[1..protected_start];
            let units = split_atomic_units(middle_slice);

            if !units.is_empty() {
                let mut dropped_bullets: Vec<String> = Vec::new();
                let mut keep_unit_from = 0usize;

                while keep_unit_from < units.len() {
                    let remaining_middle: Vec<ChatMessage> = units[keep_unit_from..]
                        .iter()
                        .flat_map(|u| u.iter().cloned())
                        .collect();
                    let current_est = estimate_messages_tokens(&compiled[..1])
                        + estimate_messages_tokens(&remaining_middle)
                        + estimate_messages_tokens(&compiled[protected_start..])
                        + estimate_tokens(&dropped_bullets.join("\n"));

                    if current_est <= trigger_budget {
                        break;
                    }

                    let unit = &units[keep_unit_from];
                    compacted_messages += unit.len();
                    for m in unit {
                        if let Some(bullet) = summarize_message_brief(m) {
                            if dropped_bullets.len() < 24 {
                                dropped_bullets.push(bullet);
                            }
                        }
                    }
                    keep_unit_from += 1;
                }

                if compacted_messages > 0 {
                    let mut next = Vec::with_capacity(compiled.len());
                    next.push(compiled[0].clone());

                    let summary_body = if dropped_bullets.is_empty() {
                        format!(
                            "[Compacted earlier context: {} messages condensed to stay within token budget.]",
                            compacted_messages
                        )
                    } else {
                        format!(
                            "[Compacted earlier context: {} messages condensed]\n{}",
                            compacted_messages,
                            dropped_bullets.join("\n")
                        )
                    };
                    next.push(ChatMessage::text(Role::User, summary_body));

                    for unit in &units[keep_unit_from..] {
                        next.extend(unit.iter().cloned());
                    }
                    next.extend(compiled[protected_start..].iter().cloned());
                    compiled = next;
                }
            }
        }

        let compiled_estimated_tokens = estimate_messages_tokens(&compiled);
        let tokens_saved = raw_estimated_tokens.saturating_sub(compiled_estimated_tokens);

        (
            compiled,
            ContextCompileReport {
                raw_estimated_tokens,
                compiled_estimated_tokens,
                tokens_saved,
                collapsed_tool_outputs,
                compacted_messages,
            },
        )
    }
}

fn is_real_user_message(msg: &ChatMessage) -> bool {
    msg.role == Role::User && !msg.content.trim_start().starts_with("[Tool result:")
}

fn is_collapsible_tool_message(msg: &ChatMessage, threshold_bytes: usize) -> bool {
    if msg.content.len() <= threshold_bytes {
        return false;
    }
    if msg.role == Role::Tool {
        return true;
    }
    msg.role == Role::User && msg.content.trim_start().starts_with("[Tool result:")
}

/// Find the index of the `keep_recent_user_turns`-th most recent real user message.
fn find_recent_turn_boundary(messages: &[ChatMessage], keep_recent_user_turns: usize) -> usize {
    if keep_recent_user_turns == 0 {
        return messages.len();
    }
    let mut seen = 0usize;
    for idx in (1..messages.len()).rev() {
        if is_real_user_message(&messages[idx]) {
            seen += 1;
            if seen >= keep_recent_user_turns {
                return idx;
            }
        }
    }
    1
}

/// Group messages into atomic units so an Assistant message with `tool_calls`
/// is never separated from its matching `Role::Tool` replies during compaction.
fn split_atomic_units(messages: &[ChatMessage]) -> Vec<Vec<ChatMessage>> {
    let mut units = Vec::new();
    let mut i = 0usize;
    while i < messages.len() {
        let mut unit = vec![messages[i].clone()];
        if messages[i].role == Role::Assistant
            && messages[i]
                .tool_calls
                .as_ref()
                .is_some_and(|tc| !tc.is_empty())
        {
            let mut j = i + 1;
            while j < messages.len() && messages[j].role == Role::Tool {
                unit.push(messages[j].clone());
                j += 1;
            }
            i = j;
        } else {
            i += 1;
        }
        units.push(unit);
    }
    units
}

fn summarize_message_brief(msg: &ChatMessage) -> Option<String> {
    if is_real_user_message(msg) {
        let first_line = msg.content.lines().next().unwrap_or("").trim();
        if !first_line.is_empty() {
            return Some(format!("- User: {}", clip_line(first_line, 120)));
        }
    } else if msg.role == Role::Assistant {
        if let Some(tcs) = msg.tool_calls.as_ref().filter(|t| !t.is_empty()) {
            let names: Vec<&str> = tcs.iter().map(|t| t.function.name.as_str()).collect();
            return Some(format!("- Assistant called tools: {}", names.join(", ")));
        }
        let first_line = msg.content.lines().next().unwrap_or("").trim();
        if !first_line.is_empty() {
            return Some(format!("- Assistant: {}", clip_line(first_line, 120)));
        }
    }
    None
}

fn estimate_messages_tokens(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .map(|m| {
            let mut tok = estimate_tokens(&m.content) + 4;
            if let Some(ref tcs) = m.tool_calls {
                for tc in tcs {
                    tok += estimate_tokens(&tc.function.name)
                        + estimate_tokens(&tc.function.arguments)
                        + 6;
                }
            }
            tok
        })
        .sum()
}

fn clip_line(line: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in line.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}
