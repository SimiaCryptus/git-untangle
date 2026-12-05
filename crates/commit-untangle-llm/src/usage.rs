use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ProviderKind;

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// Token usage extracted from a single LLM API response.
///
/// `input_tokens` represents total prompt/input tokens (including any `cache_read_tokens`
/// and `cache_write_tokens` subsets). `output_tokens` represents total completion/output
/// tokens (including reasoning/thinking tokens when reported separately).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cache_read_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cache_write_tokens: u64,
    /// Exact USD cost reported directly by the provider (e.g. OpenRouter `usage.cost`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_cost_usd: Option<f64>,
}

impl TokenUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// Recorded usage for a single LLM invocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallUsage {
    pub provider: String,
    pub model: String,
    pub usage: TokenUsage,
    pub estimated_cost_usd: Option<f64>,
}

/// Per-model aggregated usage in a `CostReport`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelCostSummary {
    pub provider: String,
    pub model: String,
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cache_read_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
    pub estimated_cost_usd: Option<f64>,
}

/// Aggregated AI cost report for a single CLI run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostReport {
    pub timestamp: String,
    pub command: String,
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cache_read_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
    pub estimated_cost_usd: Option<f64>,
    pub pricing_complete: bool,
    pub models: Vec<ModelCostSummary>,
}

/// Thread-safe collector of LLM calls and token usage across a run.
#[derive(Debug, Default)]
pub struct UsageTracker {
    calls: Mutex<Vec<CallUsage>>,
}

impl UsageTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, provider: &str, model: &str, usage: TokenUsage) {
        let estimated_cost_usd = estimate_call_cost_usd(provider, model, &usage);
        let entry = CallUsage {
            provider: provider.to_owned(),
            model: model.to_owned(),
            usage,
            estimated_cost_usd,
        };
        self.calls.lock().expect("usage tracker mutex").push(entry);
    }

    pub fn has_calls(&self) -> bool {
        !self.calls.lock().expect("usage tracker mutex").is_empty()
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().expect("usage tracker mutex").len()
    }

    /// Builds a `CostReport` for the recorded calls, or returns `None` if no AI calls were made.
    pub fn build_report(&self, command: impl Into<String>) -> Option<CostReport> {
        let calls = self.calls.lock().expect("usage tracker mutex").clone();
        if calls.is_empty() {
            return None;
        }

        let mut by_model: BTreeMap<(String, String), ModelCostSummary> = BTreeMap::new();
        let mut total_calls = 0u64;
        let mut total_input = 0u64;
        let mut total_output = 0u64;
        let mut total_cache_read = 0u64;
        let mut total_cache_write = 0u64;
        let mut total_cost = 0.0f64;
        let mut any_known_cost = false;
        let mut pricing_complete = true;

        for call in calls {
            total_calls += 1;
            total_input = total_input.saturating_add(call.usage.input_tokens);
            total_output = total_output.saturating_add(call.usage.output_tokens);
            total_cache_read = total_cache_read.saturating_add(call.usage.cache_read_tokens);
            total_cache_write = total_cache_write.saturating_add(call.usage.cache_write_tokens);

            match call.estimated_cost_usd {
                Some(c) => {
                    total_cost += c;
                    any_known_cost = true;
                }
                None => {
                    pricing_complete = false;
                }
            }

            let key = (call.provider.clone(), call.model.clone());
            let entry = by_model.entry(key).or_insert_with(|| ModelCostSummary {
                provider: call.provider,
                model: call.model,
                calls: 0,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                total_tokens: 0,
                estimated_cost_usd: None,
            });
            entry.calls += 1;
            entry.input_tokens = entry.input_tokens.saturating_add(call.usage.input_tokens);
            entry.output_tokens = entry.output_tokens.saturating_add(call.usage.output_tokens);
            entry.cache_read_tokens = entry
                .cache_read_tokens
                .saturating_add(call.usage.cache_read_tokens);
            entry.cache_write_tokens = entry
                .cache_write_tokens
                .saturating_add(call.usage.cache_write_tokens);
            entry.total_tokens = entry.input_tokens.saturating_add(entry.output_tokens);
            if let Some(c) = call.estimated_cost_usd {
                entry.estimated_cost_usd =
                    Some(round_usd(entry.estimated_cost_usd.unwrap_or(0.0) + c));
            }
        }

        let models: Vec<ModelCostSummary> = by_model.into_values().collect();
        let estimated_cost_usd = if any_known_cost {
            Some(round_usd(total_cost))
        } else {
            None
        };

        Some(CostReport {
            timestamp: current_utc_rfc3339(),
            command: command.into(),
            calls: total_calls,
            input_tokens: total_input,
            output_tokens: total_output,
            cache_read_tokens: total_cache_read,
            cache_write_tokens: total_cache_write,
            total_tokens: total_input.saturating_add(total_output),
            estimated_cost_usd,
            pricing_complete,
            models,
        })
    }
}

impl CostReport {
    /// Formats a human-readable cost report suitable for printing to stdout.
    pub fn format_human(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("AI Cost Report ({}):\n", self.command));

        if self.models.len() == 1 {
            let m = &self.models[0];
            out.push_str(&format!(
                "  Model: {}::{} ({} {})\n",
                m.provider,
                m.model,
                m.calls,
                if m.calls == 1 { "call" } else { "calls" }
            ));
        } else {
            for m in &self.models {
                let cost_part = match m.estimated_cost_usd {
                    Some(c) => format!("${c:.6}"),
                    None => "unknown".to_owned(),
                };
                out.push_str(&format!(
                    "  Model: {}::{} ({} {}, {} in / {} out, {})\n",
                    m.provider,
                    m.model,
                    m.calls,
                    if m.calls == 1 { "call" } else { "calls" },
                    format_u64_commas(m.input_tokens),
                    format_u64_commas(m.output_tokens),
                    cost_part,
                ));
            }
        }

        let cache_note = if self.cache_read_tokens > 0 || self.cache_write_tokens > 0 {
            let mut parts = Vec::new();
            if self.cache_read_tokens > 0 {
                parts.push(format!(
                    "{} cache read",
                    format_u64_commas(self.cache_read_tokens)
                ));
            }
            if self.cache_write_tokens > 0 {
                parts.push(format!(
                    "{} cache write",
                    format_u64_commas(self.cache_write_tokens)
                ));
            }
            format!(" ({})", parts.join(", "))
        } else {
            String::new()
        };

        out.push_str(&format!(
            "  Tokens: {}{} input + {} output = {} total\n",
            format_u64_commas(self.input_tokens),
            cache_note,
            format_u64_commas(self.output_tokens),
            format_u64_commas(self.total_tokens),
        ));

        match (self.estimated_cost_usd, self.pricing_complete) {
            (Some(c), true) => out.push_str(&format!("  Estimated cost: ${c:.6}\n")),
            (Some(c), false) => out.push_str(&format!(
                "  Estimated cost: ${c:.6} (partial; some models have unknown pricing)\n"
            )),
            (None, _) => out.push_str("  Estimated cost: unknown (unrecognized model pricing)\n"),
        }

        out
    }

    /// Appends this cost report as a single compact JSONL line to `path`.
    pub fn append_jsonl(&self, path: &Path) -> std::io::Result<()> {
        let line = serde_json::to_string(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut f = OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(f, "{line}")?;
        Ok(())
    }
}

/// Extracts `TokenUsage` from a provider's raw HTTP JSON response body.
pub fn extract_provider_usage(provider: ProviderKind, val: &Value) -> TokenUsage {
    match provider {
        ProviderKind::Anthropic => {
            let u = val.get("usage");
            let uncached_in = u
                .and_then(|u| u.get("input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_read = u
                .and_then(|u| u.get("cache_read_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_write = u
                .and_then(|u| u.get("cache_creation_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = u
                .and_then(|u| u.get("output_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            TokenUsage {
                input_tokens: uncached_in
                    .saturating_add(cache_read)
                    .saturating_add(cache_write),
                output_tokens: output,
                cache_read_tokens: cache_read,
                cache_write_tokens: cache_write,
                provider_cost_usd: None,
            }
        }
        ProviderKind::OpenAi | ProviderKind::OpenRouter => {
            let u = val.get("usage");
            let input = u
                .and_then(|u| u.get("prompt_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = u
                .and_then(|u| u.get("completion_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_read = u
                .and_then(|u| u.pointer("/prompt_tokens_details/cached_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let provider_cost_usd = u
                .and_then(|u| u.get("cost"))
                .and_then(Value::as_f64)
                .filter(|c| c.is_finite() && *c >= 0.0);
            TokenUsage {
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: cache_read,
                cache_write_tokens: 0,
                provider_cost_usd,
            }
        }
        ProviderKind::Gemini => {
            let u = val.get("usageMetadata");
            let input = u
                .and_then(|u| u.get("promptTokenCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let candidates = u
                .and_then(|u| u.get("candidatesTokenCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let thoughts = u
                .and_then(|u| u.get("thoughtsTokenCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_read = u
                .and_then(|u| u.get("cachedContentTokenCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            TokenUsage {
                input_tokens: input,
                output_tokens: candidates.saturating_add(thoughts),
                cache_read_tokens: cache_read,
                cache_write_tokens: 0,
                provider_cost_usd: None,
            }
        }
        ProviderKind::Ollama => {
            let input = val
                .get("prompt_eval_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = val.get("eval_count").and_then(Value::as_u64).unwrap_or(0);
            TokenUsage {
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider_cost_usd: Some(0.0),
            }
        }
    }
}

/// USD rates per 1,000,000 tokens.
#[derive(Debug, Clone, Copy)]
struct ModelRates {
    input_per_m: f64,
    output_per_m: f64,
    cache_read_multiplier: f64,
    cache_write_multiplier: f64,
}

fn lookup_model_rates(provider: &str, model: &str) -> Option<ModelRates> {
    let prov = provider.trim().to_ascii_lowercase();
    if prov == "ollama" || prov == "replay" {
        return Some(ModelRates {
            input_per_m: 0.0,
            output_per_m: 0.0,
            cache_read_multiplier: 0.0,
            cache_write_multiplier: 0.0,
        });
    }

    // Strip optional vendor prefix (e.g. OpenRouter `anthropic/claude-sonnet-4-5`)
    let raw = model.trim().to_ascii_lowercase();
    let m = raw.rsplit('/').next().unwrap_or(&raw);

    // Anthropic Claude models
    if m.starts_with("claude-opus-4-6")
        || m.starts_with("claude-opus-4.6")
        || m.starts_with("claude-opus-4-5")
        || m.starts_with("claude-opus-4.5")
    {
        return Some(ModelRates {
            input_per_m: 5.0,
            output_per_m: 25.0,
            cache_read_multiplier: 0.1,
            cache_write_multiplier: 1.25,
        });
    }
    if m.starts_with("claude-opus-4") || m.starts_with("claude-3-opus") {
        return Some(ModelRates {
            input_per_m: 15.0,
            output_per_m: 75.0,
            cache_read_multiplier: 0.1,
            cache_write_multiplier: 1.25,
        });
    }
    if m.starts_with("claude-sonnet-4")
        || m.starts_with("claude-3-7-sonnet")
        || m.starts_with("claude-3.7-sonnet")
        || m.starts_with("claude-3-5-sonnet")
        || m.starts_with("claude-3.5-sonnet")
        || m.starts_with("claude-3-sonnet")
    {
        return Some(ModelRates {
            input_per_m: 3.0,
            output_per_m: 15.0,
            cache_read_multiplier: 0.1,
            cache_write_multiplier: 1.25,
        });
    }
    if m.starts_with("claude-haiku-4") {
        return Some(ModelRates {
            input_per_m: 1.0,
            output_per_m: 5.0,
            cache_read_multiplier: 0.1,
            cache_write_multiplier: 1.25,
        });
    }
    if m.starts_with("claude-3-5-haiku") || m.starts_with("claude-3.5-haiku") {
        return Some(ModelRates {
            input_per_m: 0.80,
            output_per_m: 4.0,
            cache_read_multiplier: 0.1,
            cache_write_multiplier: 1.25,
        });
    }
    if m.starts_with("claude-3-haiku") {
        return Some(ModelRates {
            input_per_m: 0.25,
            output_per_m: 1.25,
            cache_read_multiplier: 0.1,
            cache_write_multiplier: 1.25,
        });
    }

    // OpenAI GPT / o-series models
    if m.starts_with("gpt-5-nano") || m.starts_with("gpt-5.1-nano") || m.starts_with("gpt-5.2-nano")
    {
        return Some(ModelRates {
            input_per_m: 0.05,
            output_per_m: 0.40,
            cache_read_multiplier: 0.1,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gpt-5-mini") || m.starts_with("gpt-5.1-mini") || m.starts_with("gpt-5.2-mini")
    {
        return Some(ModelRates {
            input_per_m: 0.25,
            output_per_m: 2.0,
            cache_read_multiplier: 0.1,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gpt-5") {
        return Some(ModelRates {
            input_per_m: 1.25,
            output_per_m: 10.0,
            cache_read_multiplier: 0.1,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gpt-4.1-nano") {
        return Some(ModelRates {
            input_per_m: 0.10,
            output_per_m: 0.40,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gpt-4.1-mini") {
        return Some(ModelRates {
            input_per_m: 0.40,
            output_per_m: 1.60,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gpt-4.1") {
        return Some(ModelRates {
            input_per_m: 2.0,
            output_per_m: 8.0,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gpt-4o-mini") {
        return Some(ModelRates {
            input_per_m: 0.15,
            output_per_m: 0.60,
            cache_read_multiplier: 0.5,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gpt-4o") {
        return Some(ModelRates {
            input_per_m: 2.50,
            output_per_m: 10.0,
            cache_read_multiplier: 0.5,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("o3-mini") || m.starts_with("o4-mini") || m.starts_with("o1-mini") {
        return Some(ModelRates {
            input_per_m: 1.10,
            output_per_m: 4.40,
            cache_read_multiplier: 0.5,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("o3") {
        return Some(ModelRates {
            input_per_m: 2.0,
            output_per_m: 8.0,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("o1") {
        return Some(ModelRates {
            input_per_m: 15.0,
            output_per_m: 60.0,
            cache_read_multiplier: 0.5,
            cache_write_multiplier: 1.0,
        });
    }

    // Google Gemini models
    if m.starts_with("gemini-2.5-flash-lite") || m.starts_with("gemini-3-flash-lite") {
        return Some(ModelRates {
            input_per_m: 0.10,
            output_per_m: 0.40,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gemini-2.5-flash") || m.starts_with("gemini-3-flash") {
        return Some(ModelRates {
            input_per_m: 0.30,
            output_per_m: 2.50,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gemini-2.5-pro") || m.starts_with("gemini-3-pro") {
        return Some(ModelRates {
            input_per_m: 1.25,
            output_per_m: 10.0,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gemini-2.0-flash-lite") {
        return Some(ModelRates {
            input_per_m: 0.075,
            output_per_m: 0.30,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gemini-2.0-flash") {
        return Some(ModelRates {
            input_per_m: 0.10,
            output_per_m: 0.40,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gemini-1.5-pro") {
        return Some(ModelRates {
            input_per_m: 1.25,
            output_per_m: 5.0,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }
    if m.starts_with("gemini-1.5-flash") {
        return Some(ModelRates {
            input_per_m: 0.075,
            output_per_m: 0.30,
            cache_read_multiplier: 0.25,
            cache_write_multiplier: 1.0,
        });
    }

    None
}

/// Computes the estimated USD cost of a single call from provider-reported cost or built-in rates.
pub fn estimate_call_cost_usd(provider: &str, model: &str, usage: &TokenUsage) -> Option<f64> {
    if let Some(exact) = usage.provider_cost_usd {
        return Some(round_usd(exact));
    }
    let rates = lookup_model_rates(provider, model)?;
    let uncached_input = usage.input_tokens.saturating_sub(
        usage
            .cache_read_tokens
            .saturating_add(usage.cache_write_tokens),
    );
    let cost = (uncached_input as f64 * rates.input_per_m
        + usage.cache_read_tokens as f64 * rates.input_per_m * rates.cache_read_multiplier
        + usage.cache_write_tokens as f64 * rates.input_per_m * rates.cache_write_multiplier
        + usage.output_tokens as f64 * rates.output_per_m)
        / 1_000_000.0;
    Some(round_usd(cost))
}

fn round_usd(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn format_u64_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Formats `SystemTime::now()` as an RFC-3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`)
/// without requiring external date/time crates.
fn current_utc_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_secs_rfc3339(secs)
}

fn format_unix_secs_rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil_from_days algorithm (Gregorian calendar, epoch 1970-01-01)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_usage_from_all_providers() {
        let anth = extract_provider_usage(
            ProviderKind::Anthropic,
            &json!({
                "usage": {
                    "input_tokens": 1000,
                    "output_tokens": 250,
                    "cache_read_input_tokens": 400,
                    "cache_creation_input_tokens": 100
                }
            }),
        );
        assert_eq!(anth.input_tokens, 1500);
        assert_eq!(anth.output_tokens, 250);
        assert_eq!(anth.cache_read_tokens, 400);
        assert_eq!(anth.cache_write_tokens, 100);

        let oai = extract_provider_usage(
            ProviderKind::OpenAi,
            &json!({
                "usage": {
                    "prompt_tokens": 2000,
                    "completion_tokens": 500,
                    "prompt_tokens_details": { "cached_tokens": 800 }
                }
            }),
        );
        assert_eq!(oai.input_tokens, 2000);
        assert_eq!(oai.output_tokens, 500);
        assert_eq!(oai.cache_read_tokens, 800);

        let or = extract_provider_usage(
            ProviderKind::OpenRouter,
            &json!({
                "usage": {
                    "prompt_tokens": 1000,
                    "completion_tokens": 200,
                    "cost": 0.0042
                }
            }),
        );
        assert_eq!(or.provider_cost_usd, Some(0.0042));

        let gem = extract_provider_usage(
            ProviderKind::Gemini,
            &json!({
                "usageMetadata": {
                    "promptTokenCount": 3000,
                    "candidatesTokenCount": 400,
                    "thoughtsTokenCount": 100,
                    "cachedContentTokenCount": 500
                }
            }),
        );
        assert_eq!(gem.input_tokens, 3000);
        assert_eq!(gem.output_tokens, 500);
        assert_eq!(gem.cache_read_tokens, 500);

        let ollama = extract_provider_usage(
            ProviderKind::Ollama,
            &json!({
                "prompt_eval_count": 600,
                "eval_count": 150
            }),
        );
        assert_eq!(ollama.input_tokens, 600);
        assert_eq!(ollama.output_tokens, 150);
        assert_eq!(ollama.provider_cost_usd, Some(0.0));
    }

    #[test]
    fn estimates_costs_and_formats_report() {
        let tracker = UsageTracker::new();
        assert!(!tracker.has_calls());
        assert!(tracker.build_report("git-untangle").is_none());

        // claude-sonnet-4-5: $3/M input, $15/M output
        tracker.record(
            "anthropic",
            "claude-sonnet-4-5",
            TokenUsage {
                input_tokens: 1_000_000,
                output_tokens: 100_000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider_cost_usd: None,
            },
        );
        let report = tracker.build_report("git-untangle").unwrap();
        assert_eq!(report.calls, 1);
        assert_eq!(report.total_tokens, 1_100_000);
        assert_eq!(report.estimated_cost_usd, Some(4.5));
        assert!(report.pricing_complete);

        let text = report.format_human();
        assert!(text.contains("AI Cost Report (git-untangle):"));
        assert!(text.contains("anthropic::claude-sonnet-4-5 (1 call)"));
        assert!(text.contains("1,000,000 input + 100,000 output = 1,100,000 total"));
        assert!(text.contains("$4.500000"));
    }

    #[test]
    fn formats_unix_epoch_to_rfc3339() {
        assert_eq!(format_unix_secs_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_secs_rfc3339(1_735_689_600),
            "2025-01-01T00:00:00Z"
        );
    }
}
