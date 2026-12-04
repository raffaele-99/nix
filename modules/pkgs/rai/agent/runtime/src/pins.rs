use std::{collections::HashMap, fs, path::PathBuf};

use rai_ai::Pin;

pub struct Pins {
    path: PathBuf,
    map: HashMap<String, Pin>,
}

impl Pins {
    pub fn load(path: PathBuf) -> Pins {
        let map = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<HashMap<String, Pin>>(&raw).ok())
            .unwrap_or_default();
        Pins { path, map }
    }

    pub fn get(&self, model: &str) -> Option<&Pin> {
        self.map.get(model)
    }

    pub fn all(&self) -> HashMap<String, Pin> {
        self.map.clone()
    }

    pub fn set(&mut self, model: String, pin: Pin) -> Result<(), String> {
        self.map.insert(model, pin);
        self.save()
    }

    fn save(&self) -> Result<(), String> {
        let raw = serde_json::to_string_pretty(&self.map).map_err(|e| e.to_string())?;
        fs::write(&self.path, format!("{raw}\n"))
            .map_err(|e| format!("Failed to write {}: {e}", self.path.display()))
    }
}
