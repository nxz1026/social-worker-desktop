use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};
use url::Url;
use uuid::Uuid;

pub const DEFAULT_BASE_URL: &str = "https://shegong.me";
pub const DEFAULT_SHORTCUT: &str = "Alt+Space";

fn default_client_id() -> String {
    format!("win-{}", &Uuid::new_v4().simple().to_string()[..8])
}

fn default_true() -> bool {
    true
}

fn default_shortcut() -> String {
    DEFAULT_SHORTCUT.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub base_url: String,
    #[serde(default = "default_shortcut")]
    pub floating_shortcut: String,
    #[serde(default = "default_true")]
    pub auto_sync_prompt: bool,
    #[serde(default = "default_true")]
    pub auto_sync_silent: bool,
    #[serde(default = "default_client_id")]
    pub client_id: String,
    #[serde(default = "default_true")]
    pub auto_upload_logs: bool,
    #[serde(default)]
    pub tray_close_hint_shown: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            floating_shortcut: DEFAULT_SHORTCUT.to_string(),
            auto_sync_prompt: true,
            auto_sync_silent: true,
            client_id: default_client_id(),
            auto_upload_logs: true,
            tray_close_hint_shown: false,
        }
    }
}

pub struct ConfigState {
    pub config: Mutex<AppConfig>,
    pub path: PathBuf,
}

impl ConfigState {
    pub fn load(app: &AppHandle) -> Self {
        let dir = app
            .path()
            .app_config_dir()
            .unwrap_or_else(|_| PathBuf::from("."));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("config.json");
        let mut need_persist = false;
        let cfg = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<AppConfig>(&s).ok())
            .map(|mut c| {
                if let Ok(norm) = validate_base_url(&c.base_url) {
                    c.base_url = norm;
                } else {
                    c.base_url = DEFAULT_BASE_URL.to_string();
                    need_persist = true;
                }
                if validate_shortcut(&c.floating_shortcut).is_err() {
                    c.floating_shortcut = DEFAULT_SHORTCUT.to_string();
                    need_persist = true;
                }
                if c.client_id.trim().is_empty() {
                    c.client_id = default_client_id();
                    need_persist = true;
                }
                c
            })
            .unwrap_or_else(|| {
                need_persist = true;
                AppConfig::default()
            });
        let state = Self {
            config: Mutex::new(cfg.clone()),
            path,
        };
        if need_persist {
            let _ = state.save(cfg);
        }
        state
    }

    pub fn get(&self) -> AppConfig {
        self.config.lock().unwrap().clone()
    }

    pub fn save(&self, next: AppConfig) -> Result<AppConfig, String> {
        let mut guard = self.config.lock().unwrap();
        let data = serde_json::to_string_pretty(&next)
            .map_err(|e| format!("序列化配置失败: {e}"))?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
        }
        fs::write(&self.path, data).map_err(|e| format!("写入配置失败: {e}"))?;
        *guard = next.clone();
        Ok(next)
    }
}

pub fn validate_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("服务器地址不能为空".to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|_| "服务器地址格式不正确".to_string())?;
    let host = parsed.host_str().unwrap_or("");
    if host.is_empty() {
        return Err("服务器地址缺少域名".to_string());
    }
    let is_local = host == "127.0.0.1" || host == "localhost";
    match parsed.scheme() {
        "https" => {}
        "http" if is_local => {}
        _ => return Err("出于安全考虑，服务器地址必须使用 https://".to_string()),
    }
    Ok(trimmed.to_string())
}

pub fn origin_of(url_str: &str) -> Option<String> {
    let parsed = Url::parse(url_str).ok()?;
    let host = parsed.host_str()?;
    let mut origin = format!("{}://{}", parsed.scheme(), host);
    if let Some(port) = parsed.port() {
        origin.push(':');
        origin.push_str(&port.to_string());
    }
    Some(origin)
}

pub fn validate_shortcut(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("快捷键不能为空".to_string());
    }
    let parts: Vec<&str> = trimmed.split('+').map(|p| p.trim()).collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return Err("快捷键格式应包含修饰键和主键，例如 Alt+Space".to_string());
    }
    let has_mod = parts[..parts.len() - 1]
        .iter()
        .all(|p| matches!(p.to_ascii_lowercase().as_str(), "ctrl" | "control" | "alt" | "shift" | "super" | "meta"));
    if !has_mod {
        return Err("修饰键仅支持 Ctrl / Alt / Shift / Super".to_string());
    }
    Ok(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_base_url() {
        assert_eq!(validate_base_url("https://shegong.me/").unwrap(), "https://shegong.me");
        assert_eq!(validate_base_url("http://127.0.0.1:8001/").unwrap(), "http://127.0.0.1:8001");
        assert!(validate_base_url("http://shegong.me").is_err());
        assert!(validate_base_url("not-a-url").is_err());
    }

    #[test]
    fn test_validate_shortcut() {
        assert_eq!(validate_shortcut("Alt+Space").unwrap(), "Alt+Space");
        assert_eq!(validate_shortcut("Ctrl + Shift + K").unwrap(), "Ctrl+Shift+K");
        assert!(validate_shortcut("Space").is_err());
        assert!(validate_shortcut("Foo+K").is_err());
    }
}
