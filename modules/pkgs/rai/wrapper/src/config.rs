use std::{env, path::PathBuf};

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
