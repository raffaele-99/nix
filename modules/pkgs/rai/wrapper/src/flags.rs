use std::{env, path::PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::{
    Args,
    config::SandboxConfig,
    daybreak::Daybreak,
    project_config::{self, GoalLimit, ModelKey, Project, RaiConfig, SubagentModel},
    workspace::{self, Profile},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Ro,
    Rw,
    RwGit,
    Session,
    None,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Ro => "ro",
            Mode::Rw => "rw",
            Mode::RwGit => "rw_git",
            Mode::Session => "session",
            Mode::None => "none",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shared {
    Ro,
    Rw,
    RwGit,
}

impl Shared {
    pub const ALL: [Shared; 3] = [Shared::Ro, Shared::Rw, Shared::RwGit];

    pub fn id(self) -> &'static str {
        match self {
            Shared::Ro => "ro",
            Shared::Rw => "rw",
            Shared::RwGit => "rw_git",
        }
    }
}

impl From<Shared> for Mode {
    fn from(shared: Shared) -> Mode {
        match shared {
            Shared::Ro => Mode::Ro,
            Shared::Rw => Mode::Rw,
            Shared::RwGit => Mode::RwGit,
        }
    }
}

pub struct Flags {
    pub profile: Profile,
    pub mode: Mode,
    pub cwd: Option<PathBuf>,
    pub model: Option<ModelKey>,
    pub daybreak: Option<Daybreak>,
    pub subagent_model: Option<SubagentModel>,
    pub default_goal: Option<String>,
    pub goal_limit: Option<GoalLimit>,
    pub project: Project,
    pub sandbox: SandboxConfig,
}

impl Flags {
    pub fn from_args(args: &Args) -> Result<Flags> {
        let profile = if args.search {
            Profile::Search
        } else if args.bare {
            Profile::Bare
        } else {
            Profile::Standard
        };

        let cwd = (profile.sandboxed() && (args.cwd || args.ro_cwd || args.git))
            .then(current_dir)
            .transpose()?;
        let (mut project, agents_md) = match &cwd {
            Some(cwd) => (
                project_config::find(cwd)?,
                project_config::read_agents_md(cwd)?,
            ),
            None => (None, None),
        };
        let sandbox = if profile.sandboxed() {
            let overrides = project
                .as_mut()
                .and_then(|(path, config)| config.sandbox.take().map(|s| (path.as_path(), s)));
            SandboxConfig::load(&workspace::user_config_path()?, overrides)?
        } else {
            SandboxConfig::default()
        };
        let config = project.as_ref().map(|(_, c)| c);

        let mode = if !profile.sandboxed() {
            Mode::None
        } else if args.git || (args.cwd && config.is_some_and(|c| c.git)) {
            Mode::RwGit
        } else if args.cwd {
            Mode::Rw
        } else if args.ro_cwd {
            Mode::Ro
        } else {
            Mode::Session
        };

        if let Some(model) = &args.model {
            ensure_allowed("Model", model, &project)?;
        }

        let subagent_model = match &args.subagent_model {
            Some(model) => Some(model.clone()),
            None if profile.subagents() => config.and_then(|c| c.subagent_model.clone()),
            None => None,
        };
        if let Some(SubagentModel::Model(key)) = &subagent_model {
            ensure_allowed("Subagent model", key, &project)?;
        }

        let sandbox_fingerprint = if cwd.is_some() {
            sandbox.fingerprint()
        } else {
            None
        };

        Ok(Flags {
            profile,
            mode,
            cwd,
            model: args.model.clone(),
            daybreak: args.daybreak.or_else(|| config.and_then(|c| c.daybreak)),
            subagent_model,
            default_goal: config
                .and_then(|c| c.default_goal.clone())
                .filter(|g| !g.trim().is_empty()),
            goal_limit: config.and_then(|c| c.goal_limit),
            project: Project {
                config: project.map(|(_, config)| config),
                agents_md,
                sandbox_fingerprint,
            },
            sandbox,
        })
    }
}

fn current_dir() -> Result<PathBuf> {
    env::current_dir()
        .and_then(|p| p.canonicalize())
        .context("Failed to resolve the current directory")
}

fn ensure_allowed(
    label: &str,
    model: &ModelKey,
    project: &Option<(PathBuf, RaiConfig)>,
) -> Result<()> {
    if let Some((path, config)) = project
        && let Some(allowed) = &config.models_list
        && !allowed.contains(model)
    {
        bail!(
            "{label} '{model}' is not in \"models-list\" of {}",
            path.display()
        );
    }
    Ok(())
}
