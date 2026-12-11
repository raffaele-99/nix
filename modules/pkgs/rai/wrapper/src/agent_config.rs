use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::Serialize;
use tempfile::{TempDir, tempdir};

use crate::{
    daybreak::Daybreak,
    flags::Mode,
    project_config::{GoalLimit, ModelKey, SubagentModel},
};

#[derive(Serialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum AgentConfig<'a> {
    Server {
        workspace: &'a str,
        system_prompt: String,
        subagent_system_prompt: String,
        pi_bridge: String,
        bash: bool,
        web_search: Option<String>,
        subagents: bool,
        models: Option<&'a [ModelKey]>,
        db_path: PathBuf,
        sandbox_dir: PathBuf,
        pins_path: PathBuf,
        socket_path: PathBuf,
        user_config_path: PathBuf,
    },
    Client {
        socket: &'a Path,
        session: Option<&'a str>,
        mode: Mode,
        model: Option<&'a ModelKey>,
        daybreak: Option<Daybreak>,
        subagent_model: Option<&'a SubagentModel>,
        default_goal: Option<&'a str>,
        goal_limit: Option<GoalLimit>,
    },
}

impl AgentConfig<'_> {
    pub fn write(&self) -> Result<(TempDir, PathBuf)> {
        let dir = tempdir().context("Failed to create config dir")?;
        let path = dir.path().join("config.json");
        fs::write(&path, serde_json::to_string(self)?)
            .with_context(|| format!("Failed to write {}", path.display()))?;
        Ok((dir, path))
    }
}
