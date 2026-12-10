use std::env;

use crate::{
    Args,
    config::{self, SandboxConfig},
    daybreak::Daybreak,
    project_config::{self, GoalLimit, Project, SubagentModel},
    workspace::Profile,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Ro,
    Rw,
    RwGit,
    Session,
    None,
}

impl Mode {
    pub const SHARED: [Mode; 3] = [Mode::Ro, Mode::Rw, Mode::RwGit];

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Ro => "ro",
            Mode::Rw => "rw",
            Mode::RwGit => "rw_git",
            Mode::Session => "session",
            Mode::None => "none",
        }
    }

    pub fn shared_id(self) -> &'static str {
        match self {
            Mode::Ro => "ro",
            Mode::Rw => "rw",
            Mode::RwGit => "rw-git",
            Mode::Session => unreachable!("session sandboxes have random ids"),
            Mode::None => unreachable!("no sandbox has no id"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Flags {
    pub profile: Profile,
    pub mode: Mode,
    pub model: Option<String>,
    pub daybreak: Option<Daybreak>,
    pub subagent_model: Option<SubagentModel>,
    pub default_goal: Option<String>,
    pub goal_limit: Option<GoalLimit>,
    pub project: Project,
    pub sandbox: SandboxConfig,
}

impl Flags {
    pub fn from_args(args: &Args) -> Result<Flags, String> {
        let profile = if args.search {
            Profile::Search
        } else if args.bare {
            Profile::Bare
        } else {
            Profile::Standard
        };

        let share_cwd = profile.sandboxed() && (args.cwd || args.ro_cwd || args.git);
        let (mut project, agents_md) = if share_cwd {
            let cwd = env::current_dir()
                .map_err(|e| format!("Failed to resolve the current directory: {e}"))?;
            (
                project_config::find(&cwd)?,
                project_config::read_agents_md(&cwd)?,
            )
        } else {
            (None, None)
        };
        let sandbox = if profile.sandboxed() {
            let overrides = project
                .as_mut()
                .and_then(|(path, config)| config.sandbox.take().map(|s| (path.as_path(), s)));
            SandboxConfig::load(&config::path()?, overrides)?
        } else {
            SandboxConfig::default()
        };
        let config_git = project.as_ref().is_some_and(|(_, c)| c.git);

        let mode = if !profile.sandboxed() {
            Mode::None
        } else if args.git || (args.cwd && config_git) {
            Mode::RwGit
        } else if args.cwd {
            Mode::Rw
        } else if args.ro_cwd {
            Mode::Ro
        } else {
            Mode::Session
        };

        if let (Some(model), Some((path, config))) = (&args.model, &project)
            && let Some(allowed) = &config.models_list
            && !allowed.contains(model)
        {
            return Err(format!(
                "Model '{model}' is not in \"models-list\" of {}",
                path.display()
            ));
        }

        let subagent_model = match &args.subagent_model {
            Some(model) => Some(SubagentModel::try_from(model.clone())?),
            None if profile.subagents() => {
                project.as_ref().and_then(|(_, c)| c.subagent_model.clone())
            }
            None => None,
        };

        if let (Some(key), Some((path, config))) = (
            subagent_model.as_ref().and_then(SubagentModel::key),
            &project,
        ) && let Some(allowed) = &config.models_list
            && !allowed.iter().any(|m| m == key)
        {
            return Err(format!(
                "Subagent model '{key}' is not in \"models-list\" of {}",
                path.display()
            ));
        }

        let daybreak = args
            .daybreak
            .or_else(|| project.as_ref().and_then(|(_, c)| c.daybreak));

        let default_goal = project
            .as_ref()
            .and_then(|(_, c)| c.default_goal.clone())
            .filter(|g| !g.trim().is_empty());
        let goal_limit = project.as_ref().and_then(|(_, c)| c.goal_limit);

        Ok(Flags {
            profile,
            mode,
            model: args.model.clone(),
            daybreak,
            subagent_model,
            default_goal,
            goal_limit,
            project: Project {
                config: project.map(|(_, config)| config),
                agents_md,
                sandbox_fingerprint: if share_cwd {
                    sandbox.fingerprint()
                } else {
                    None
                },
            },
            sandbox,
        })
    }

    pub fn share_cwd(&self) -> bool {
        !matches!(self.mode, Mode::Session | Mode::None)
    }
}
