use serde::{Deserialize, Serialize};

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
    Output { id: u64, data: String },
    Exit { id: u64, code: i32 },
    TimedOut { id: u64, secs: f64 },
    Aborted { id: u64 },
    Error { id: u64, message: String },
}

impl Message {
    pub fn id(&self) -> u64 {
        match self {
            Message::Output { id, .. }
            | Message::Exit { id, .. }
            | Message::TimedOut { id, .. }
            | Message::Aborted { id }
            | Message::Error { id, .. } => *id,
        }
    }

    pub fn is_final(&self) -> bool {
        !matches!(self, Message::Output { .. })
    }
}
