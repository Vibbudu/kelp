use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use tracing::info;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_extensions")]
    pub supported_extensions: Vec<String>,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_max_results")]
    pub max_results: usize,
    #[serde(default = "default_search_paths")]
    pub search_paths: Vec<String>,
    #[serde(default = "default_excluded_paths")]
    pub excluded_paths: Vec<String>,
    #[serde(default = "default_true")]
    pub auto_hide_on_blur: bool,
    #[serde(default = "default_true")]
    pub always_on_top: bool,
    #[serde(default = "default_animation_speed")]
    pub animation_speed_ms: usize,
    #[serde(default)]
    pub debug_logging: bool,
    #[serde(default)]
    pub launch_at_startup: bool,
    #[serde(default = "default_true")]
    pub power_failsafe: bool,
    #[serde(default = "default_web_engine")]
    pub default_web_engine: String,
    #[serde(default = "default_web_bang")]
    pub web_bang_prefix: String,
    #[serde(default = "default_false")]
    pub first_run: bool,
    #[serde(default = "default_web_shortcuts")]
    pub web_shortcuts: Vec<WebShortcut>,
    #[serde(default)]
    pub pinned_items: Vec<PinnedItem>,
    #[serde(default)]
    pub config_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WebShortcut {
    pub name: String,
    pub alias: String,
    pub url: String,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PinnedItem {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub extension: String,
    #[serde(default)]
    pub parent_folder: String,
    pub file_type: String,
    #[serde(default)]
    pub match_type: String,
}

fn default_web_shortcuts() -> Vec<WebShortcut> {
    vec![
        WebShortcut { name: "WhatsApp Web".to_string(), alias: "wa".to_string(), url: "https://web.whatsapp.com".to_string(), icon: Some("forum".to_string()) },
        WebShortcut { name: "YouTube".to_string(), alias: "yt".to_string(), url: "https://youtube.com".to_string(), icon: Some("smart_display".to_string()) },
        WebShortcut { name: "GitHub".to_string(), alias: "gh".to_string(), url: "https://github.com".to_string(), icon: Some("code".to_string()) },
        WebShortcut { name: "Gmail".to_string(), alias: "gmail".to_string(), url: "https://mail.google.com".to_string(), icon: Some("mail".to_string()) },
        WebShortcut { name: "Google Calendar".to_string(), alias: "cal".to_string(), url: "https://calendar.google.com".to_string(), icon: Some("calendar_month".to_string()) },
        WebShortcut { name: "ChatGPT".to_string(), alias: "gpt".to_string(), url: "https://chatgpt.com".to_string(), icon: Some("chat".to_string()) },
        WebShortcut { name: "Gemini".to_string(), alias: "gemini".to_string(), url: "https://gemini.google.com".to_string(), icon: Some("auto_awesome".to_string()) },
        WebShortcut { name: "Claude".to_string(), alias: "claude".to_string(), url: "https://claude.ai".to_string(), icon: Some("psychology".to_string()) },
    ]
}

fn default_false() -> bool { false }
fn default_true() -> bool { true }
fn default_hotkey() -> String { "Alt+Space".to_string() }
fn default_theme() -> String { "dark".to_string() }
fn default_max_results() -> usize { 15 }
fn default_animation_speed() -> usize { 150 }
fn default_web_engine() -> String { "google".to_string() }
fn default_web_bang() -> String { "!b".to_string() }
fn default_excluded_paths() -> Vec<String> { Vec::new() }

fn default_extensions() -> Vec<String> {
    let exts = [
        "", "exe", "lnk", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "rtf",
        "json", "xml", "yaml", "yml", "csv", "png", "jpg", "jpeg", "webp", "gif", "bmp", "ico",
        "svg", "mp4", "mkv", "mov", "avi", "mp3", "wav", "flac", "zip", "rar", "7z", "tar", "gz",
        "rs", "cpp", "c", "h", "py", "js", "ts", "tsx", "jsx", "java", "cs", "html", "css", "toml",
        "bat", "cmd", "ps1", "psm1", "msi", "msix", "sql", "env", "log", "ini", "cfg", "conf",
        "iso", "vue", "svelte", "dart", "apk", "epub", "m4a", "ogg", "opus", "wasm", "sh",
        "go", "rb", "php", "swift", "kt", "kts", "lua", "reg", "url"
    ];
    exts.iter().map(|s| s.to_string()).collect()
}

fn default_search_paths() -> Vec<String> {
    vec![
        "%USERPROFILE%\\Desktop".to_string(),
        "%USERPROFILE%\\Documents".to_string(),
        "%USERPROFILE%\\Downloads".to_string(),
        "%USERPROFILE%\\Music".to_string(),
        "%USERPROFILE%\\Pictures".to_string(),
        "%USERPROFILE%\\Videos".to_string(),
        "%ProgramData%\\Microsoft\\Windows\\Start Menu\\Programs".to_string(),
        "%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs".to_string(),
    ]
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            supported_extensions: default_extensions(),
            hotkey: default_hotkey(),
            theme: default_theme(),
            max_results: default_max_results(),
            search_paths: default_search_paths(),
            excluded_paths: default_excluded_paths(),
            auto_hide_on_blur: true,
            always_on_top: true,
            animation_speed_ms: default_animation_speed(),
            debug_logging: false,
            launch_at_startup: false,
            power_failsafe: true,
            default_web_engine: default_web_engine(),
            web_bang_prefix: default_web_bang(),
            first_run: true,
            web_shortcuts: default_web_shortcuts(),
            pinned_items: Vec::new(),
            config_version: 1,
        }
    }
}

impl AppConfig {
    /// Loads the configuration file, or creates a default one if it doesn't exist.
    pub fn load_or_create(config_path: &Path) -> Self {
        if config_path.exists() {
            if let Ok(content) = fs::read_to_string(config_path) {
                if let Ok(mut config) = serde_json::from_str::<AppConfig>(&content) {
                    if config.config_version < 1 {
                        let has_whatsapp = config.web_shortcuts.iter().any(|sc| {
                            sc.alias.eq_ignore_ascii_case("wa")
                                || sc.url.to_lowercase().contains("web.whatsapp.com")
                        });
                        if !has_whatsapp {
                            config.web_shortcuts.insert(
                                0,
                                WebShortcut {
                                    name: "WhatsApp Web".to_string(),
                                    alias: "wa".to_string(),
                                    url: "https://web.whatsapp.com".to_string(),
                                    icon: Some("forum".to_string()),
                                },
                            );
                        }
                        config.config_version = 1;
                        let _ = config.save(config_path);
                    }
                    info!("Loaded configuration from {:?}", config_path);
                    return config;
                }
            }
        }
        
        let default_config = Self::default();
        let _ = default_config.save(config_path);
        default_config
    }

    /// Saves configuration to disk safely
    pub fn save(&self, config_path: &Path) -> std::io::Result<()> {
        if let Some(parent) = config_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        fs::write(config_path, json)?;
        info!("Saved configuration to {:?}", config_path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_loads_legacy_and_adds_whatsapp_once() {
        let temp_dir = std::env::temp_dir().join(format!(
            "kelp_test_cfg_{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let cfg_path = temp_dir.join("config.json");
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::fs::write(&cfg_path, r#"{"hotkey": "Alt+Space", "web_shortcuts": [{"name": "YouTube", "alias": "yt", "url": "https://youtube.com"}]}"#).unwrap();

        let loaded = AppConfig::load_or_create(&cfg_path);
        assert_eq!(loaded.config_version, 1);
        assert!(loaded.pinned_items.is_empty());
        assert!(loaded.web_shortcuts.iter().any(|s| s.alias == "wa" && s.url == "https://web.whatsapp.com"));

        // If user deletes WhatsApp Web, reloading must NOT re-add it
        let mut modified = loaded.clone();
        modified.web_shortcuts.retain(|s| s.alias != "wa");
        modified.save(&cfg_path).unwrap();

        let reloaded = AppConfig::load_or_create(&cfg_path);
        assert!(!reloaded.web_shortcuts.iter().any(|s| s.alias == "wa"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
