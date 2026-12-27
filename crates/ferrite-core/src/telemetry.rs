use std::time::{SystemTime, UNIX_EPOCH};

use ferrite_protocol::{
    ChatUsage, TokenTelemetrySummary, ToolOutputMetric, ToolOutputStats, TurnUsageRecord,
};
use serde::{Deserialize, Serialize};

/// Return current UNIX timestamp in milliseconds.
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Lightweight CJK-aware token estimator used for baseline budgeting and
/// fallback telemetry when a provider does not emit usage counts.
///
/// - ASCII characters average ~4 chars per token.
/// - Non-ASCII / CJK characters average ~1.5 chars per token (roughly 2 tokens per 3 chars).
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut ascii_chars = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_chars += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    let ascii_tokens = ascii_chars.div_ceil(4);
    let non_ascii_tokens = (non_ascii_chars * 2).div_ceil(3);
    (ascii_tokens + non_ascii_tokens).max(1)
}

/// Estimate API cost in USD for a single turn based on provider & model.
///
/// Uses published DeepSeek V3/R1 pricing (including 90% cache-hit discount)
/// and `$0.0` for local Ollama runs.
pub fn estimate_turn_cost_usd(
    provider: &str,
    model: &str,
    prompt_tokens: usize,
    cached_tokens: usize,
    completion_tokens: usize,
) -> f64 {
    let provider_lower = provider.to_lowercase();
    if provider_lower == "ollama" {
        return 0.0;
    }

    let uncached_prompt = prompt_tokens.saturating_sub(cached_tokens) as f64;
    let cached = cached_tokens as f64;
    let completion = completion_tokens as f64;

    // Prices in USD per 1,000,000 tokens: (uncached_input, cached_input, output)
    let (in_rate, cache_rate, out_rate) = match provider_lower.as_str() {
        "deepseek" => {
            if model.to_lowercase().contains("reasoner") {
                (0.55, 0.14, 2.19)
            } else {
                (0.28, 0.028, 0.42)
            }
        }
        "anthropic" | "claude" => (3.00, 0.30, 15.00),
        "openai" | "azure" => (2.50, 1.25, 10.00),
        _ => (0.0, 0.0, 0.0),
    };

    (uncached_prompt * in_rate + cached * cache_rate + completion * out_rate) / 1_000_000.0
}

/// Per-session token & tool-output efficiency telemetry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionTelemetry {
    #[serde(default)]
    pub turns: Vec<TurnUsageRecord>,
    #[serde(default)]
    pub tool_metrics: Vec<ToolOutputMetric>,
}

impl SessionTelemetry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record usage reported by a provider response.
    pub fn record_usage(&mut self, provider: &str, model: &str, usage: &ChatUsage) {
        let prompt_tokens = usage.prompt_tokens;
        let cached_tokens = usage.effective_cached_tokens();
        let completion_tokens = usage.completion_tokens;
        let total_tokens = usage.effective_total_tokens();
        let estimated_cost_usd = estimate_turn_cost_usd(
            provider,
            model,
            prompt_tokens,
            cached_tokens,
            completion_tokens,
        );

        self.turns.push(TurnUsageRecord {
            timestamp_ms: now_millis(),
            provider: provider.to_string(),
            model: model.to_string(),
            prompt_tokens,
            cached_tokens,
            completion_tokens,
            total_tokens,
            estimated: false,
            estimated_cost_usd,
        });
    }

    /// Record estimated usage when a provider omitted the `usage` field.
    pub fn record_estimated_turn(
        &mut self,
        provider: &str,
        model: &str,
        prompt_tokens: usize,
        completion_tokens: usize,
    ) {
        let total_tokens = prompt_tokens.saturating_add(completion_tokens);
        let estimated_cost_usd =
            estimate_turn_cost_usd(provider, model, prompt_tokens, 0, completion_tokens);
        self.turns.push(TurnUsageRecord {
            timestamp_ms: now_millis(),
            provider: provider.to_string(),
            model: model.to_string(),
            prompt_tokens,
            cached_tokens: 0,
            completion_tokens,
            total_tokens,
            estimated: true,
            estimated_cost_usd,
        });
    }

    /// Record a tool execution's raw vs emitted output size.
    pub fn record_tool_output(
        &mut self,
        tool: &str,
        success: bool,
        emitted_content: &str,
        stats: Option<&ToolOutputStats>,
    ) {
        let (raw_bytes, raw_lines, emitted_bytes, emitted_lines, truncated) = match stats {
            Some(s) => (
                s.raw_bytes,
                s.raw_lines,
                s.emitted_bytes,
                s.emitted_lines,
                s.truncated,
            ),
            None => {
                let bytes = emitted_content.len();
                let lines = emitted_content.lines().count();
                (bytes, lines, bytes, lines, false)
            }
        };

        self.tool_metrics.push(ToolOutputMetric {
            timestamp_ms: now_millis(),
            tool: tool.to_string(),
            success,
            raw_bytes,
            raw_lines,
            emitted_bytes,
            emitted_lines,
            truncated,
        });
    }

    /// Compute aggregated token and truncation metrics for the session.
    pub fn summary(&self) -> TokenTelemetrySummary {
        let mut s = TokenTelemetrySummary {
            total_requests: self.turns.len(),
            total_tool_calls: self.tool_metrics.len(),
            ..Default::default()
        };

        for turn in &self.turns {
            s.total_prompt_tokens = s.total_prompt_tokens.saturating_add(turn.prompt_tokens);
            s.total_cached_tokens = s.total_cached_tokens.saturating_add(turn.cached_tokens);
            s.total_completion_tokens = s
                .total_completion_tokens
                .saturating_add(turn.completion_tokens);
            s.total_tokens = s.total_tokens.saturating_add(turn.total_tokens);
            s.estimated_cost_usd += turn.estimated_cost_usd;
        }

        if s.total_prompt_tokens > 0 {
            s.cache_hit_rate =
                (s.total_cached_tokens as f64 / s.total_prompt_tokens as f64).clamp(0.0, 1.0);
        }

        for metric in &self.tool_metrics {
            if metric.truncated {
                s.truncated_tool_calls += 1;
            }
            s.raw_tool_bytes = s.raw_tool_bytes.saturating_add(metric.raw_bytes);
            s.emitted_tool_bytes = s.emitted_tool_bytes.saturating_add(metric.emitted_bytes);
            s.bytes_saved_by_truncation = s
                .bytes_saved_by_truncation
                .saturating_add(metric.raw_bytes.saturating_sub(metric.emitted_bytes));
        }

        s
    }
}
