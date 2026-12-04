use serde::{Deserialize, Serialize};

use crate::ModelInfo;

pub const OPENROUTER: &str = "openrouter";
pub const ROUTING_API: &str = "openai-completions";

// Derived from a 31-call agentic session: 32,350 fresh input and 25,030 output
// tokens, scaled to a 100k-token final context with perfect prompt caching.
const CONTEXT_TOKENS: f64 = 100_000.0;
const EMPIRICAL_INPUT_TOKENS: f64 = 32_350.0;
const EMPIRICAL_OUTPUT_TOKENS: f64 = 25_030.0;
const EMPIRICAL_CALLS: f64 = 31.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Throughput {
    pub level: String,
    pub tps: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EndpointRow {
    pub tag: String,
    pub provider: String,
    pub quant: String,
    pub zdr: Option<bool>,
    pub context: Option<u64>,
    /// USD per million tokens.
    pub prompt: f64,
    pub completion: f64,
    pub cache_read: f64,
    pub throughput: Vec<Throughput>,
}

impl EndpointRow {
    pub fn cost(&self) -> f64 {
        let growth = (EMPIRICAL_INPUT_TOKENS + EMPIRICAL_OUTPUT_TOKENS) / EMPIRICAL_CALLS;
        let turns = CONTEXT_TOKENS / growth;
        let cache_tokens = CONTEXT_TOKENS * (turns - 1.0) / 2.0;
        let share = EMPIRICAL_INPUT_TOKENS / (EMPIRICAL_INPUT_TOKENS + EMPIRICAL_OUTPUT_TOKENS);
        let input_tokens = share * CONTEXT_TOKENS;
        let output_tokens = (1.0 - share) * CONTEXT_TOKENS;
        // Providers that report no cache-read price get no caching discount.
        let cache_price = if self.cache_read > 0.0 {
            self.cache_read
        } else {
            self.prompt
        };
        (cache_price * cache_tokens + self.prompt * input_tokens + self.completion * output_tokens)
            / 1e6
    }

    pub fn tps(&self, level: &str) -> Option<f64> {
        self.throughput
            .iter()
            .find(|t| t.level == level)
            .and_then(|t| t.tps)
    }

    /// Percentile levels present in any row, ordered numerically.
    pub fn levels(rows: &[EndpointRow]) -> Vec<String> {
        let mut levels: Vec<String> = rows
            .iter()
            .flat_map(|row| row.throughput.iter().map(|t| t.level.clone()))
            .collect();
        levels.sort_by_key(|level| level[1..].parse::<u32>().unwrap_or(0));
        levels.dedup();
        levels
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pin {
    pub tag: String,
    pub provider: String,
    pub quant: String,
    /// Estimated session cost (USD) from the picker table; absent on older pins.
    #[serde(default)]
    pub cost: Option<f64>,
    /// When `cost` was last recomputed, in ms; absent forces a refresh.
    #[serde(default)]
    pub cost_at: Option<i64>,
    pub pinned_at: i64,
}

pub fn routable(model: &ModelInfo) -> bool {
    model.provider == OPENROUTER && model.api == ROUTING_API
}
