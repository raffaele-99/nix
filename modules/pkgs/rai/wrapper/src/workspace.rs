use std::{
    env, fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Standard,
    Search,
    Bare,
}

impl Profile {
    pub fn sandboxed(self) -> bool {
        self == Profile::Standard
    }

    pub fn web_search(self) -> bool {
        self != Profile::Bare
    }

    pub fn subagents(self) -> bool {
        self == Profile::Standard
    }
}

pub struct Workspace {
    pub name: String,
    pub dir: PathBuf,
    pub cwd: Option<PathBuf>,
    pub profile: Profile,
}

impl Workspace {
    pub fn resolve(share_cwd: bool, profile: Profile) -> Result<Workspace, String> {
        let root = state_root()?.join("workspaces");

        let (name, cwd) = match profile {
            Profile::Search => ("search".to_string(), None),
            Profile::Bare => ("bare".to_string(), None),
            Profile::Standard if share_cwd => {
                let cwd = env::current_dir()
                    .and_then(|p| p.canonicalize())
                    .map_err(|e| format!("Failed to resolve the current directory: {e}"))?;
                (cwd_workspace_name(&cwd), Some(cwd))
            }
            Profile::Standard => ("general".to_string(), None),
        };
        let workspace = Workspace {
            dir: root.join(&name),
            name,
            cwd,
            profile,
        };

        workspace.ensure_dirs()?;

        if let Some(cwd) = &workspace.cwd {
            fs::write(workspace.dir.join("cwd"), cwd.as_os_str().as_encoded_bytes())
                .map_err(|e| format!("Failed to write workspace info: {e}"))?;
        }

        Ok(workspace)
    }

    fn ensure_dirs(&self) -> Result<(), String> {
        let dirs = [
            self.db_dir(),
            self.run_dir(),
            self.sandboxes_dir(),
            state_root()?.join("sockets"),
        ];
        for dir in dirs {
            fs::create_dir_all(&dir)
                .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
        }
        Ok(())
    }

    pub fn db_dir(&self) -> PathBuf {
        self.dir.join("db")
    }

    pub fn run_dir(&self) -> PathBuf {
        self.dir.join("run")
    }

    pub fn sandboxes_dir(&self) -> PathBuf {
        self.dir.join("sandboxes")
    }

    pub fn sandbox_dir(&self, id: &str) -> PathBuf {
        self.sandboxes_dir().join(id)
    }

    pub fn sandbox_meta(&self, id: &str) -> PathBuf {
        self.sandboxes_dir().join(format!("{id}.json"))
    }

    pub fn socket(&self) -> PathBuf {
        let digest = Sha256::digest(self.dir.to_string_lossy().as_bytes());
        let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
        state_root()
            .map(|root| root.join("sockets").join(format!("{hex}.sock")))
            .unwrap_or_else(|_| self.dir.join("server.sock"))
    }

    pub fn launch_lock(&self) -> PathBuf {
        self.dir.join("launch.lock")
    }

    pub fn server_lock(&self) -> PathBuf {
        self.dir.join("server.lock")
    }

    pub fn project_config_snapshot(&self) -> PathBuf {
        self.dir.join("project-config.json")
    }

    pub fn log_file(&self) -> PathBuf {
        self.dir.join("server.log")
    }

    pub fn tools_log_file(&self) -> PathBuf {
        self.dir.join("tools.log")
    }
}

pub fn pins_file() -> Result<PathBuf, String> {
    let root = state_root()?;
    fs::create_dir_all(&root).map_err(|e| format!("Failed to create {}: {e}", root.display()))?;
    let path = root.join("openrouter-pins.json");
    if !path.exists() {
        fs::write(&path, "{}\n").map_err(|e| format!("Failed to create {}: {e}", path.display()))?;
    }
    Ok(path)
}

fn state_root() -> Result<PathBuf, String> {
    let base = match env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => env::home_dir()
            .ok_or("Could not find home directory")?
            .join(".local/state"),
    };
    Ok(base.join("rai"))
}

fn cwd_workspace_name(cwd: &Path) -> String {
    let hash = Sha256::digest(cwd.as_os_str().as_encoded_bytes());
    let hex: String = hash.iter().take(8).map(|b| format!("{b:02x}")).collect();

    let base: String = cwd
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();

    if base.is_empty() {
        format!("cwd-{hex}")
    } else {
        format!("cwd-{base}-{hex}")
    }
}
