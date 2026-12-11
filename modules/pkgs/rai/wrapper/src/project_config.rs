use std::{
    fmt, fs,
    ops::Deref,
    path::{Path, PathBuf},
    str::FromStr,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{config::SandboxConfig, daybreak::Daybreak};

pub const CONFIG_FILE: &str = "rai-config.json";
pub const AGENTS_FILE: &str = "AGENTS.md";

#[derive(Debug, PartialEq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub config: Option<RaiConfig>,
    pub agents_md: Option<String>,
    // Compare effective sandbox settings without persisting environment values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_fingerprint: Option<String>,
}

#[derive(Debug, PartialEq, Default, Deserialize, Serialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct ModelKey(String);

impl TryFrom<String> for ModelKey {
    type Error = String;

    fn try_from(key: String) -> Result<Self, Self::Error> {
        match key.split_once('/') {
            Some((provider, id)) if !provider.is_empty() && !id.is_empty() => Ok(ModelKey(key)),
            _ => Err(format!("Invalid model '{key}': must be <provider>/<id>")),
        }
    }
}

impl FromStr for ModelKey {
    type Err = String;

    fn from_str(key: &str) -> Result<Self, Self::Err> {
        key.to_string().try_into()
    }
}

impl From<ModelKey> for String {
    fn from(key: ModelKey) -> Self {
        key.0
    }
}

impl fmt::Display for ModelKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

const INHERIT: &str = "inherit";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub enum SubagentModel {
    Inherit,
    Model(ModelKey),
}

impl TryFrom<String> for SubagentModel {
    type Error = String;

    fn try_from(model: String) -> Result<Self, Self::Error> {
        if model == INHERIT {
            return Ok(SubagentModel::Inherit);
        }
        ModelKey::try_from(model.clone())
            .map(SubagentModel::Model)
            .map_err(|_| {
                format!("Invalid subagent model '{model}': must be {INHERIT} or <provider>/<id>")
            })
    }
}

impl FromStr for SubagentModel {
    type Err = String;

    fn from_str(model: &str) -> Result<Self, Self::Err> {
        model.to_string().try_into()
    }
}

impl From<SubagentModel> for String {
    fn from(model: SubagentModel) -> Self {
        match model {
            SubagentModel::Inherit => INHERIT.to_string(),
            SubagentModel::Model(key) => key.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "Vec<ModelKey>", into = "Vec<ModelKey>")]
pub struct ModelsList(Vec<ModelKey>);

impl TryFrom<Vec<ModelKey>> for ModelsList {
    type Error = &'static str;

    fn try_from(models: Vec<ModelKey>) -> Result<Self, Self::Error> {
        if models.is_empty() {
            return Err("models list must not be empty");
        }
        Ok(ModelsList(models))
    }
}

impl From<ModelsList> for Vec<ModelKey> {
    fn from(list: ModelsList) -> Self {
        list.0
    }
}

impl Deref for ModelsList {
    type Target = [ModelKey];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub fn find(cwd: &Path) -> Result<Option<(PathBuf, RaiConfig)>> {
    let Some(path) = cwd
        .ancestors()
        .map(|dir| dir.join(CONFIG_FILE))
        .find(|path| path.exists())
    else {
        return Ok(None);
    };

    let config = read_json(&path)?;
    Ok(Some((path, config)))
}

pub fn read_agents_md(cwd: &Path) -> Result<Option<String>> {
    let path = cwd.join(AGENTS_FILE);
    if !path.is_file() {
        return Ok(None);
    }

    let contents =
        fs::read_to_string(&path).with_context(|| format!("Failed to read {}", path.display()))?;

    Ok(Some(contents).filter(|c| !c.trim().is_empty()))
}

pub fn save_snapshot(path: &Path, project: &Project) -> Result<()> {
    fs::write(path, serde_json::to_string(project)?)
        .with_context(|| format!("Failed to write {}", path.display()))
}

pub fn load_snapshot(path: &Path) -> Result<Project> {
    read_json(path)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let contents =
        fs::read_to_string(path).with_context(|| format!("Failed to read {}", path.display()))?;
    serde_json::from_str(&contents).with_context(|| format!("Invalid {}", path.display()))
}
