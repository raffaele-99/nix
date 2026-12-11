use serde::{Deserialize, Serialize};

use crate::ModelInfo;

pub const OPENROUTER: &str = "openrouter";
pub const ROUTING_API: &str = "openai-completions";

const CONTEXT_TOKENS: f64 = 100_000.0;
const EMPIRICAL_INPUT_TOKENS: f64 = 32_350.0;
const EMPIRICAL_OUTPUT_TOKENS: f64 = 25_030.0;
const EMPIRICAL_CALLS: f64 = 31.0;
const TURNS: f64 =
    CONTEXT_TOKENS * EMPIRICAL_CALLS / (EMPIRICAL_INPUT_TOKENS + EMPIRICAL_OUTPUT_TOKENS);
const CACHE_TOKENS: f64 = CONTEXT_TOKENS * (TURNS - 1.0) / 2.0;
const INPUT_SHARE: f64 = EMPIRICAL_INPUT_TOKENS / (EMPIRICAL_INPUT_TOKENS + EMPIRICAL_OUTPUT_TOKENS);
const INPUT_TOKENS: f64 = INPUT_SHARE * CONTEXT_TOKENS;
const OUTPUT_TOKENS: f64 = (1.0 - INPUT_SHARE) * CONTEXT_TOKENS;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Throughput {
    pub percentile: u32,
    pub tps: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EndpointRow {
    pub tag: String,
    pub provider: String,
    pub quant: String,
    pub zdr: Option<bool>,
    pub context: Option<u64>,
    pub prompt: f64,
    pub completion: f64,
    pub cache_read: f64,
    pub throughput: Vec<Throughput>,
}

impl EndpointRow {
    pub fn cost(&self) -> f64 {
        let cache_price = if self.cache_read > 0.0 {
            self.cache_read
        } else {
            self.prompt
        };
        (cache_price * CACHE_TOKENS + self.prompt * INPUT_TOKENS + self.completion * OUTPUT_TOKENS)
            / 1e6
    }

    pub fn tps(&self, percentile: u32) -> Option<f64> {
        self.throughput
            .iter()
            .find(|t| t.percentile == percentile)
            .and_then(|t| t.tps)
    }
}

pub fn percentiles(rows: &[EndpointRow]) -> Vec<u32> {
    let mut levels: Vec<u32> = rows
        .iter()
        .flat_map(|row| row.throughput.iter().map(|t| t.percentile))
        .collect();
    levels.sort_unstable();
    levels.dedup();
    levels
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pin {
    pub tag: String,
    pub provider: String,
    pub quant: String,
    #[serde(default)]
    pub cost: Option<f64>,
    #[serde(default)]
    pub cost_at: Option<i64>,
    pub pinned_at: i64,
}

pub fn routable(model: &ModelInfo) -> bool {
    model.provider == OPENROUTER && model.api == ROUTING_API
}
