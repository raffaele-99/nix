use std::{
    fmt::Display,
    fs,
    ops::Deref,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{config::SandboxConfig, daybreak::Daybreak};

pub const CONFIG_FILE: &str = "rai-config.json";
pub const AGENTS_FILE: &str = "AGENTS.md";

#[derive(Clone, Debug, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub config: Option<RaiConfig>,
    pub agents_md: Option<String>,
    // Compare effective sandbox settings without persisting environment values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_fingerprint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RaiConfig {
    #[serde(default)]
    pub git: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxConfig>,
    pub models_list: Option<ModelsList>,
    pub daybreak: Option<Daybreak>,
    pub subagent_model: Option<SubagentModel>,
    pub default_goal: Option<String>,
    pub goal_limit: Option<GoalLimit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct GoalLimit(f64);

impl Eq for GoalLimit {}

impl TryFrom<f64> for GoalLimit {
    type Error = String;

    fn try_from(percent: f64) -> Result<Self, Self::Error> {
        if !(percent > 0.0 && percent <= 100.0) {
            return Err(format!(
                "Invalid goal limit {percent}: must be a percentage between 0 and 100"
            ));
        }
        Ok(GoalLimit(percent))
    }
}

impl From<GoalLimit> for f64 {
    fn from(limit: GoalLimit) -> Self {
        limit.0
    }
}

pub const INHERIT: &str = "inherit";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct SubagentModel(String);

impl SubagentModel {
    pub fn key(&self) -> Option<&str> {
        (self.0 != INHERIT).then_some(&self.0)
    }
}

impl TryFrom<String> for SubagentModel {
    type Error = String;

    fn try_from(model: String) -> Result<Self, Self::Error> {
        if model != INHERIT && !valid_model_key(&model) {
            return Err(format!(
                "Invalid subagent model '{model}': must be {INHERIT} or <provider>/<id>"
            ));
        }
        Ok(SubagentModel(model))
    }
}

impl From<SubagentModel> for String {
    fn from(model: SubagentModel) -> Self {
        model.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct ModelsList(Vec<String>);

impl TryFrom<Vec<String>> for ModelsList {
    type Error = String;

    fn try_from(models: Vec<String>) -> Result<Self, Self::Error> {
        if models.is_empty() {
            return Err("models list must not be empty".to_string());
        }
        if let Some(bad) = models.iter().find(|m| !valid_model_key(m)) {
            return Err(format!("Invalid model '{bad}': must be <provider>/<id>"));
        }
        Ok(ModelsList(models))
    }
}

impl From<ModelsList> for Vec<String> {
    fn from(list: ModelsList) -> Self {
        list.0
    }
}

impl Deref for ModelsList {
    type Target = [String];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn valid_model_key(key: &str) -> bool {
    key.split_once('/')
        .is_some_and(|(provider, id)| !provider.is_empty() && !id.is_empty())
}

fn invalid(path: &Path, msg: impl Display) -> String {
    format!("Invalid {}: {}", path.display(), msg)
}

pub fn find(cwd: &Path) -> Result<Option<(PathBuf, RaiConfig)>, String> {
    let Some(path) = cwd
        .ancestors()
        .map(|dir| dir.join(CONFIG_FILE))
        .find(|path| path.exists())
    else {
        return Ok(None);
    };

    let contents = fs::read_to_string(&path).map_err(|e| invalid(&path, e))?;
    let config: RaiConfig = serde_json::from_str(&contents).map_err(|e| invalid(&path, e))?;

    Ok(Some((path, config)))
}

pub fn read_agents_md(cwd: &Path) -> Result<Option<String>, String> {
    let path = cwd.join(AGENTS_FILE);
    if !path.is_file() {
        return Ok(None);
    }

    let contents = fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;

    Ok(Some(contents).filter(|c| !c.trim().is_empty()))
}

pub fn snapshot(project: &Project) -> String {
    serde_json::to_string(project).expect("Failed to serialize project snapshot")
}

pub fn load_snapshot(path: &Path) -> Result<Project, String> {
    let contents = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    serde_json::from_str(&contents).map_err(|e| invalid(path, e))
}
