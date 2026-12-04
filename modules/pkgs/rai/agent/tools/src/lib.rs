use serde::{Deserialize, Serialize};

pub const ABORTED: &str = "aborted";
pub const TIMEOUT_PREFIX: &str = "timeout";

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Exec {
        id: u64,
        command: String,
        timeout: Option<f64>,
    },
    Abort {
        id: u64,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Stdout { id: u64, data: String },
    Stderr { id: u64, data: String },
    Exit { id: u64, code: i32 },
    Error { id: u64, message: String },
}
