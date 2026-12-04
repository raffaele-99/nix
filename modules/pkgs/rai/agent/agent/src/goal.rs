use rai_ai::Tool;
use serde_json::json;

pub const NAME: &str = "complete_goal";
pub const RESULT: &str = "Goal marked complete.";

pub fn tool() -> Tool {
    Tool {
        name: NAME.to_string(),
        description: "Mark the current active goal complete. Call this only once the goal's \
            objective is fully achieved and verified."
            .to_string(),
        parameters: json!({
            "type": "object",
            "properties": {},
        }),
    }
}
