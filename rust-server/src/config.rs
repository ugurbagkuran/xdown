use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub downloads_dir: String,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: usize,
    #[serde(default = "default_max_concurrent_tasks")]
    pub max_concurrent_tasks: usize,
    #[serde(default = "default_max_global_connections")]
    pub max_global_connections: usize,
    #[serde(default = "default_true")]
    pub show_notifications: bool,
    #[serde(default = "default_playback_speed")]
    pub default_playback_speed: f64,
    #[serde(default)]
    pub auto_upload_transfer: bool,
    #[serde(default = "default_transfer_provider")]
    pub transfer_provider: String,
    #[serde(default)]
    pub relay_url: String,
    #[serde(default)]
    pub relay_token: String,
    #[serde(default = "default_egress_limit_gb")]
    pub egress_limit_gb: u64,
}

fn default_max_concurrency() -> usize {
    16
}
fn default_max_concurrent_tasks() -> usize {
    4
}
fn default_max_global_connections() -> usize {
    32
}
fn default_true() -> bool {
    true
}
fn default_playback_speed() -> f64 {
    1.0
}
fn default_transfer_provider() -> String {
    "gofile".to_string()
}
fn default_egress_limit_gb() -> u64 {
    100
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            downloads_dir: default_downloads_dir(),
            max_concurrency: default_max_concurrency(),
            max_concurrent_tasks: default_max_concurrent_tasks(),
            max_global_connections: default_max_global_connections(),
            show_notifications: true,
            default_playback_speed: 1.0,
            auto_upload_transfer: false,
            transfer_provider: default_transfer_provider(),
            relay_url: String::new(),
            relay_token: String::new(),
            egress_limit_gb: default_egress_limit_gb(),
        }
    }
}

fn default_downloads_dir() -> String {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("downloads")
        .to_string_lossy()
        .to_string()
}

fn looks_like_windows_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/')
}

pub fn settings_file_path(static_dir: &Path) -> PathBuf {
    static_dir.join("settings.json")
}

pub fn load_settings(static_dir: &Path) -> AppSettings {
    let mut settings = AppSettings::default();
    let path = settings_file_path(static_dir);
    if let Ok(content) = std::fs::read_to_string(&path) {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&content) {
            if let Some(dir) = parsed.get("downloadsDir").and_then(|v| v.as_str()) {
                if !dir.trim().is_empty() && !(cfg!(unix) && looks_like_windows_path(dir.trim())) {
                    settings.downloads_dir = dir.trim().to_string();
                }
            }
            if let Some(mc) = parsed.get("maxConcurrency").and_then(|v| v.as_u64()) {
                settings.max_concurrency = (mc as usize).clamp(1, 32);
            }
            if let Some(mct) = parsed.get("maxConcurrentTasks").and_then(|v| v.as_u64()) {
                settings.max_concurrent_tasks = (mct as usize).clamp(1, 10);
            }
            if let Some(mgc) = parsed.get("maxGlobalConnections").and_then(|v| v.as_u64()) {
                settings.max_global_connections = (mgc as usize).clamp(4, 64);
            }
            if let Some(sn) = parsed.get("showNotifications").and_then(|v| v.as_bool()) {
                settings.show_notifications = sn;
            }
            if let Some(ps) = parsed.get("defaultPlaybackSpeed").and_then(|v| v.as_f64()) {
                settings.default_playback_speed = ps;
            }
            if let Some(au) = parsed.get("autoUploadTransfer").and_then(|v| v.as_bool()) {
                settings.auto_upload_transfer = au;
            }
            if let Some(tp) = parsed.get("transferProvider").and_then(|v| v.as_str()) {
                if tp == "gofile" || tp == "buzzheavier" {
                    settings.transfer_provider = tp.to_string();
                }
            }
            if let Some(ru) = parsed.get("relayUrl").and_then(|v| v.as_str()) {
                settings.relay_url = ru.trim().trim_end_matches('/').to_string();
            }
            if let Some(rt) = parsed.get("relayToken").and_then(|v| v.as_str()) {
                settings.relay_token = rt.trim().to_string();
            }
            if let Some(el) = parsed.get("egressLimitGb").and_then(|v| v.as_u64()) {
                settings.egress_limit_gb = el.clamp(1, 100_000);
            }
        }
    }

    if let Ok(dir) = std::env::var("DOWNLOADS_DIR") {
        if !dir.trim().is_empty() {
            settings.downloads_dir = dir.trim().to_string();
        }
    }
    if let Ok(mct) = std::env::var("MAX_CONCURRENT_TASKS") {
        if let Ok(v) = mct.trim().parse::<usize>() {
            settings.max_concurrent_tasks = v.clamp(1, 10);
        }
    }
    if let Ok(mgc) = std::env::var("MAX_GLOBAL_CONNECTIONS") {
        if let Ok(v) = mgc.trim().parse::<usize>() {
            settings.max_global_connections = v.clamp(4, 64);
        }
    }
    if let Ok(au) = std::env::var("AUTO_UPLOAD_TRANSFER") {
        let lower = au.trim().to_lowercase();
        settings.auto_upload_transfer = lower == "1" || lower == "true" || lower == "yes";
    }
    if let Ok(tp) = std::env::var("TRANSFER_PROVIDER") {
        let lower = tp.trim().to_lowercase();
        if lower == "gofile" || lower == "buzzheavier" {
            settings.transfer_provider = lower;
        }
    }
    if let Ok(ru) = std::env::var("RELAY_URL") {
        let trimmed = ru.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            settings.relay_url = trimmed.to_string();
        }
    }
    if let Ok(rt) = std::env::var("RELAY_TOKEN") {
        let trimmed = rt.trim();
        if !trimmed.is_empty() {
            settings.relay_token = trimmed.to_string();
        }
    }
    if let Ok(el) = std::env::var("EGRESS_LIMIT_GB") {
        if let Ok(v) = el.trim().parse::<u64>() {
            settings.egress_limit_gb = v.clamp(1, 100_000);
        }
    }

    let _ = std::fs::create_dir_all(&settings.downloads_dir);
    settings
}

pub fn save_settings(static_dir: &Path, settings: &AppSettings) -> Result<(), String> {
    let path = settings_file_path(static_dir);
    let json = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    std::fs::write(path, json).map_err(|e| e.to_string())
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub static_dir: PathBuf,
    pub auth_user: Option<String>,
    pub auth_pass: Option<String>,
}

impl ServerConfig {
    pub fn from_env() -> Self {
        let host = std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
        let port = std::env::var("PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(3000);

        let static_dir = if let Ok(s) = std::env::var("STATIC_DIR") {
            PathBuf::from(s)
        } else if Path::new("index.html").exists() {
            PathBuf::from(".")
        } else if Path::new("../index.html").exists() {
            PathBuf::from("..")
        } else {
            PathBuf::from(".")
        };

        let auth_user = std::env::var("XDOWN_USER").ok().filter(|s| !s.is_empty());
        let auth_pass = std::env::var("XDOWN_PASS").ok().filter(|s| !s.is_empty());

        Self {
            host,
            port,
            static_dir,
            auth_user,
            auth_pass,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferRecord {
    pub file: String,
    pub provider: String,
    pub url: String,
    pub size: u64,
    pub uploaded_at: String,
}

pub fn transfers_file_path(downloads_dir: &str) -> PathBuf {
    Path::new(downloads_dir).join(".xdown-transfers.json")
}

pub fn load_transfers(downloads_dir: &str) -> HashMap<String, TransferRecord> {
    let path = transfers_file_path(downloads_dir);
    if let Ok(content) = std::fs::read_to_string(path) {
        if let Ok(map) = serde_json::from_str::<HashMap<String, TransferRecord>>(&content) {
            return map;
        }
    }
    HashMap::new()
}

pub fn save_transfers(downloads_dir: &str, map: &HashMap<String, TransferRecord>) {
    let _ = std::fs::create_dir_all(downloads_dir);
    let path = transfers_file_path(downloads_dir);
    if let Ok(json) = serde_json::to_string_pretty(map) {
        let _ = std::fs::write(path, json);
    }
}

pub fn read_process_rss_mb() -> f64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(kb_str) = rest.split_whitespace().next() {
                        if let Ok(kb) = kb_str.parse::<f64>() {
                            return (kb / 1024.0 * 100.0).round() / 100.0;
                        }
                    }
                }
            }
        }
    }
    0.0
}
