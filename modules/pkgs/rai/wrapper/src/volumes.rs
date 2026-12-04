use std::{fmt::Display, fs, path::Path};

pub enum VolAccess {
    Ro,
    Rw,
}

pub fn volume(host: impl Display, guest: impl Display, access: VolAccess) -> [String; 2] {
    let mut mount = format!("type=bind,source={host},target={guest}");
    if matches!(access, VolAccess::Ro) {
        mount.push_str(",readonly");
    }
    ["--mount".to_string(), mount]
}

pub fn ensure_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("Failed to create {}: {e}", path.display()))
}

pub fn ensure_file(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    if !path.exists() {
        fs::write(path, "").map_err(|e| format!("Failed to create {}: {e}", path.display()))?;
    }
    Ok(())
}