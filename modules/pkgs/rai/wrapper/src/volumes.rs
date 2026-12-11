use std::{fmt::Display, fs, path::Path};

use anyhow::{Context, Result};

pub enum VolAccess {
    Ro,
    Rw,
}

pub fn volume(host: impl Display, guest: impl Display, access: VolAccess) -> [String; 2] {
    // Docker parses --mount as CSV, even when invoked without a shell.
    fn field(s: String) -> String {
        if s.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", s.replace('"', "\"\""))
        } else {
            s
        }
    }
    let mut mount = format!(
        "type=bind,{},{}",
        field(format!("source={host}")),
        field(format!("target={guest}"))
    );
    if matches!(access, VolAccess::Ro) {
        mount.push_str(",readonly");
    }
    ["--mount".to_string(), mount]
}

pub fn ensure_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("Failed to create {}", path.display()))
}

pub fn ensure_file(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    if !path.exists() {
        fs::write(path, "").with_context(|| format!("Failed to create {}", path.display()))?;
    }
    Ok(())
}
