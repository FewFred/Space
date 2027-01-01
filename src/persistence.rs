use std::path::PathBuf;

// ---------- Historique persistant ----------

pub fn history_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        PathBuf::from(appdata)
            .join("space-analyzer")
            .join("history.json")
    } else {
        PathBuf::from("history.json")
    }
}

pub fn load_history() -> Vec<PathBuf> {
    std::fs::read_to_string(history_path())
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

pub fn save_history(history: &[PathBuf]) {
    let path = history_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let names: Vec<String> = history.iter().map(|p| p.display().to_string()).collect();
    if let Ok(json) = serde_json::to_string(&names) {
        let _ = std::fs::write(path, json);
    }
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
pub struct Settings {
    pub dark: bool,
    pub sort: String,
    // None = jamais défini (défaut historique). Some(vec![]) = liste volontairement vide.
    pub exclusions: Option<Vec<String>>,
}

pub fn settings_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        PathBuf::from(appdata)
            .join("space-analyzer")
            .join("settings.json")
    } else {
        PathBuf::from("settings.json")
    }
}

pub fn load_settings_from(path: &std::path::Path) -> Settings {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn load_settings() -> Settings {
    load_settings_from(&settings_path())
}

pub fn save_settings_to(path: &std::path::Path, s: &Settings) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(s) {
        let _ = std::fs::write(path, json);
    }
}

pub fn save_settings(s: &Settings) {
    save_settings_to(&settings_path(), s);
}
