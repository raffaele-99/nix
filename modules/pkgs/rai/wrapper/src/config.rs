use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::volumes::{VolAccess, volume};

#[derive(Clone, Debug, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SandboxConfig {
    mounts: Vec<Mount>,
    env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Mount {
    source: PathBuf,
    target: PathBuf,
    #[serde(default = "read_only")]
    read_only: bool,
}

fn read_only() -> bool {
    true
}

#[derive(Deserialize)]
struct UserConfig {
    #[serde(default)]
    sandbox: SandboxConfig,
}

impl SandboxConfig {
    pub fn load(
        global: &Path,
        project: Option<(&Path, SandboxConfig)>,
    ) -> Result<Self, String> {
        let raw = fs::read_to_string(global)
            .map_err(|e| format!("Failed to read {}: {e}", global.display()))?;
        let UserConfig { mut sandbox } =
            serde_json::from_str(&raw).map_err(|e| format!("Invalid {}: {e}", global.display()))?;
        sandbox.resolve(global)?;
        if let Some((path, mut overrides)) = project {
            overrides.resolve(path)?;
            let targets: BTreeSet<_> = overrides.mounts.iter().map(|m| &m.target).collect();
            sandbox.mounts.retain(|m| !targets.contains(&m.target));
            sandbox.mounts.extend(overrides.mounts);
            sandbox.env.extend(overrides.env);
        }
        for mount in &sandbox.mounts {
            let meta = fs::metadata(&mount.source)
                .map_err(|e| format!("Sandbox mount {}: {e}", mount.source.display()))?;
            if !meta.is_file() && !meta.is_dir() {
                return Err(format!(
                    "Sandbox mount {} must be a file or directory",
                    mount.source.display()
                ));
            }
        }
        Ok(sandbox)
    }

    fn resolve(&mut self, config: &Path) -> Result<(), String> {
        let invalid = |msg: String| format!("Invalid {}: {msg}", config.display());
        let mut targets = BTreeSet::new();
        for mount in &mut self.mounts {
            if mount.source.as_os_str().is_empty() {
                return Err(invalid("empty sandbox mount source".into()));
            }
            mount.source = config
                .parent()
                .unwrap_or(Path::new("."))
                .join(&mount.source);
            if mount.target.as_os_str().as_encoded_bytes().contains(&0)
                || !mount.target.is_absolute()
                || mount.target == Path::new("/")
                || mount.target.components().any(|c| c == Component::ParentDir)
            {
                return Err(invalid(format!(
                    "sandbox mount target must be absolute, not /, and contain no '..': {}",
                    mount.target.display()
                )));
            }
            if !targets.insert(&mount.target) {
                return Err(invalid(format!(
                    "duplicate sandbox mount target {}",
                    mount.target.display()
                )));
            }
        }
        for (key, value) in &self.env {
            if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
                return Err(invalid(format!(
                    "invalid sandbox environment entry {key:?}"
                )));
            }
        }
        Ok(())
    }

    pub fn fingerprint(&self) -> Option<String> {
        if self == &Self::default() {
            return None;
        }
        let bytes = serde_json::to_vec(self).expect("serializable sandbox config");
        Some(format!("{:x}", Sha256::digest(bytes)))
    }

    pub fn apply(&self, cmd: &mut Command) {
        for m in &self.mounts {
            cmd.args(volume(
                m.source.display(),
                m.target.display(),
                if m.read_only {
                    VolAccess::Ro
                } else {
                    VolAccess::Rw
                },
            ));
        }
        for (key, value) in &self.env {
            cmd.arg("--env").arg(format!("{key}={value}"));
        }
    }
}

pub fn path() -> Result<PathBuf, String> {
    let base = match env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => env::home_dir()
            .ok_or("Could not find home directory")?
            .join(".config"),
    };
    let path = base.join("rai").join("config.json");
    if !path.is_file() {
        return Err(format!("{} does not exist", path.display()));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn combines_layers_and_builds_literal_docker_args() {
        let dir = tempdir().unwrap();
        let project_dir = dir.path().join("repo");
        fs::create_dir(&project_dir).unwrap();
        fs::write(project_dir.join("tool,linux"), "").unwrap();
        let global = dir.path().join("config.json");
        fs::write(&global, json!({"defaultModel":"x/y", "sandbox": {
            "mounts": [{"source":".", "target":"/inputs"}, {"source":"old", "target":"/opt/rai/bin/tool"}],
            "env": {"GLOBAL":"yes", "URL":"old"}
        }}).to_string()).unwrap();
        let project = project_dir.join("rai-config.json");
        fs::write(
            &project,
            json!({"sandbox": {
                "mounts": [{"source":"tool,linux", "target":"/opt/rai/bin/tool", "readOnly":false}],
                "env": {"URL":"new value=$HOME", "EMPTY":""}
            }})
            .to_string(),
        )
        .unwrap();
        let (_, project_config) = crate::project_config::find(&project_dir).unwrap().unwrap();
        let overrides = project_config.sandbox.unwrap();
        let sandbox = SandboxConfig::load(&global, Some((&project, overrides))).unwrap();
        let mut cmd = Command::new("docker");
        sandbox.apply(&mut cmd);
        let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "--mount",
                &format!(
                    "type=bind,source={}/.,target=/inputs,readonly",
                    dir.path().display()
                ),
                "--mount",
                &format!(
                    "type=bind,\"source={}/tool,linux\",target=/opt/rai/bin/tool",
                    project_dir.display()
                ),
                "--env",
                "EMPTY=",
                "--env",
                "GLOBAL=yes",
                "--env",
                "URL=new value=$HOME"
            ]
        );
        assert!(sandbox.fingerprint().is_some());
    }

    #[test]
    fn old_global_config_adds_no_args() {
        let dir = tempdir().unwrap();
        let global = dir.path().join("config.json");
        fs::write(&global, r#"{"defaultModel":"x/y"}"#).unwrap();
        let sandbox = SandboxConfig::load(&global, None).unwrap();
        let mut cmd = Command::new("docker");
        sandbox.apply(&mut cmd);
        assert_eq!(cmd.get_args().count(), 0);
        assert_eq!(sandbox.fingerprint(), None);
    }

    #[test]
    fn rejects_invalid_settings_before_starting_docker() {
        let dir = tempdir().unwrap();
        let global = dir.path().join("config.json");
        for invalid in [
            json!({"unknown":true}),
            json!({"env":{"A":1}}),
            json!({"env":{"A=B":"x"}}),
            json!({"env":{"A":"a\0b"}}),
            json!({"mounts":[{"source":"missing", "target":"/tool"}]}),
            json!({"mounts":[{"source":".", "target":"relative"}]}),
            json!({"mounts":[{"source":".", "target":"/a/../b"}]}),
            json!({"mounts":[{"source":".", "target":"/a"},{"source":".", "target":"/a/"}]}),
        ] {
            fs::write(&global, json!({"sandbox": invalid}).to_string()).unwrap();
            assert!(
                SandboxConfig::load(&global, None).is_err(),
                "accepted {invalid}"
            );
        }
    }
}
