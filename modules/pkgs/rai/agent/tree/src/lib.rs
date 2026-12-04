mod store;
mod types;

pub use rai_ai::{AssistantMessage, Block, StopReason, ToolCall, Usage};
pub use store::Store;
pub use types::*;

pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
