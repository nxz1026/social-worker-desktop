use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Manager};
use url::Url;
use uuid::Uuid;

pub const DEFAULT_BASE_URL: &str = "https://shegong.me";

fn default_client_id() -> String {
    format!("win-{}", &Uuid::new_v4().simple().to_string()[..8])
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub base_url: String,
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
    #[serde(default = "default_true")]
    pub show_pet: bool,
    #[serde(default)]
    pub authorized_dirs: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            auto_sync_prompt: true,
            auto_sync_silent: true,
            client_id: default_client_id(),
            auto_upload_logs: true,
            tray_close_hint_shown: false,
            show_pet: true,
            authorized_dirs: Vec::new(),
        }
    }
}

pub struct ConfigState {
    pub config: Mutex<AppConfig>,
    pub path: PathBuf,
}

fn fallback_data_dir() -> PathBuf {
    std::env::temp_dir().join("social-worker")
}

fn write_atomic(path: &Path, data: &str) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| "无法确定配置目录".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("config.json"),
        Uuid::new_v4().simple()
    );
    let tmp_path = parent.join(tmp_name);
    let write_res = (|| -> Result<(), String> {
        let mut f = fs::File::create(&tmp_path).map_err(|e| format!("创建临时配置文件失败: {e}"))?;
        use std::io::Write;
        f.write_all(data.as_bytes()).map_err(|e| format!("写入临时配置失败: {e}"))?;
        f.sync_all().map_err(|e| format!("刷盘临时配置失败: {e}"))?;
        drop(f);
        fs::rename(&tmp_path, path).map_err(|e| format!("替换配置文件失败: {e}"))?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

impl ConfigState {
    pub fn load(app: &AppHandle) -> Self {
        let dir = app
            .path()
            .app_config_dir()
            .unwrap_or_else(|_| fallback_data_dir());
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
        self.config.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn save(&self, next: AppConfig) -> Result<AppConfig, String> {
        let mut guard = self.config.lock().unwrap_or_else(|e| e.into_inner());
        let data = serde_json::to_string_pretty(&next)
            .map_err(|e| format!("序列化配置失败: {e}"))?;
        write_atomic(&self.path, &data)?;
        *guard = next.clone();
        Ok(next)
    }

    pub fn update<F>(&self, f: F) -> Result<AppConfig, String>
    where
        F: FnOnce(&mut AppConfig),
    {
        let mut guard = self.config.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = guard.clone();
        f(&mut next);
        let data = serde_json::to_string_pretty(&next)
            .map_err(|e| format!("序列化配置失败: {e}"))?;
        write_atomic(&self.path, &data)?;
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

/// 校验目标 URL 的 Origin 与配置的 `base_url` 严格一致，防止 `x-token` 或本机文件被外发至任意第三方域名。
pub fn verify_url_origin(target_url: &str, base_url: &str) -> Result<(), String> {
    let target_origin = origin_of(target_url).ok_or_else(|| "目标地址格式无效".to_string())?;
    let allowed_origin = origin_of(base_url).ok_or_else(|| "服务器基准地址无效".to_string())?;
    if target_origin != allowed_origin {
        return Err(format!("已拒绝向非受信任来源发起请求：{target_origin}"));
    }
    Ok(())
}

/// 剥离 Windows 扩展长度前缀 `\\?\X:\`，并拦截 UNC/设备路径与相对盘符路径。
fn strip_verbatim_and_check_prefix(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if trimmed.contains('\0') {
        return Err("路径包含非法空字符".to_string());
    }
    let slash_norm = trimmed.replace('\\', "/");
    if slash_norm
        .get(..8)
        .map(|p| p.eq_ignore_ascii_case("//?/unc/"))
        .unwrap_or(false)
    {
        return Err("出于安全考虑，不允许访问网络共享或 UNC 路径。".to_string());
    }
    if let Some(rest) = slash_norm.strip_prefix("//?/") {
        let b = rest.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/' {
            return Ok(rest.to_string());
        }
        return Err("出于安全考虑，不允许访问设备或特殊命名空间路径。".to_string());
    }
    if slash_norm.starts_with("//./") || slash_norm.starts_with("//") {
        return Err("出于安全考虑，不允许访问网络共享（UNC）或设备路径。".to_string());
    }
    let b = slash_norm.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if b.len() >= 3 && b[2] != b'/' {
            return Err("出于安全考虑，不允许使用相对盘符路径（如 C:..\\）。".to_string());
        }
    }
    Ok(slash_norm)
}

/// 将路径规范化为小写、正斜杠、无尾斜杠字符串，用于白名单前缀比较（跨平台单测友好）。
pub fn normalize_dir_key(raw: &str) -> String {
    let Ok(mut s) = strip_verbatim_and_check_prefix(raw) else {
        return String::new();
    };
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s.to_ascii_lowercase()
}

/// 若路径或其祖先目录在磁盘上存在，解析符号链接/联接点后的真实路径，防止 symlink 绕过。
fn canonicalize_if_exists(raw: &str) -> Option<String> {
    let p = Path::new(raw.trim());
    if p.exists() {
        return fs::canonicalize(p)
            .ok()
            .map(|c| c.to_string_lossy().to_string());
    }
    // 对尚未创建的目标文件/子目录，逐级上溯到最近存在的祖先并 canonicalize
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p;
    loop {
        if let Some(name) = cur.file_name() {
            missing.push(name.to_os_string());
        }
        cur = cur.parent()?;
        if cur.as_os_str().is_empty() {
            return None;
        }
        if cur.exists() {
            let mut base = fs::canonicalize(cur).ok()?;
            for seg in missing.into_iter().rev() {
                base.push(seg);
            }
            return Some(base.to_string_lossy().to_string());
        }
    }
}

fn check_hard_blocked_key(raw: &str) -> Option<String> {
    let stripped = match strip_verbatim_and_check_prefix(raw) {
        Ok(s) => s,
        Err(reason) => return Some(reason),
    };
    if Path::new(&stripped).components().any(|c| matches!(c, Component::ParentDir)) {
        return Some("路径不允许包含上级跳转（..）。".to_string());
    }
    let mut norm = stripped;
    while norm.contains("//") {
        norm = norm.replace("//", "/");
    }
    while norm.len() > 1 && norm.ends_with('/') {
        norm.pop();
    }
    let norm = norm.to_ascii_lowercase();
    if norm.is_empty() {
        return Some("路径不能为空".to_string());
    }
    // 拦截盘符根目录（如 C: / C:/ / D: / D:/）或 /
    if norm == "/" || (norm.len() == 2 && norm.as_bytes()[1] == b':' && norm.as_bytes()[0].is_ascii_alphabetic()) {
        return Some("出于安全考虑，不允许授权或扫描整个磁盘根目录，请指定具体业务子文件夹。".to_string());
    }
    // 拦截路径穿越（跨平台兼容 Windows 风格路径）
    if norm.split('/').any(|seg| seg == "..") {
        return Some("路径不允许包含上级跳转（..）。".to_string());
    }
    // Windows 系统与程序目录
    let win_prefixes = [
        "c:/windows",
        "c:/program files",
        "c:/program files (x86)",
        "c:/programdata",
        "c:/system volume information",
        "c:/$recycle.bin",
    ];
    for p in win_prefixes {
        if norm == p || norm.starts_with(&format!("{p}/")) {
            return Some("出于系统安全考虑，不允许访问 Windows 系统或程序目录。".to_string());
        }
    }
    // 任意路径下的高敏子目录
    let sensitive_segs = ["appdata", ".ssh", ".gnupg", ".aws", ".kube"];
    for seg in norm.split('/') {
        if sensitive_segs.contains(&seg) {
            return Some(format!("出于隐私与安全考虑，不允许访问敏感目录（{seg}）。"));
        }
    }
    // Unix 系统目录
    for p in ["/etc", "/usr", "/sys", "/proc", "/bin", "/sbin", "/dev", "/boot"] {
        if norm == p || norm.starts_with(&format!("{p}/")) {
            return Some("出于系统安全考虑，不允许访问系统目录。".to_string());
        }
    }
    None
}

/// 系统敏感目录硬拦截：即便用户请求授权也永久拒绝（同时校验符号链接真实目标）。
pub fn is_hard_blocked_path(raw: &str) -> Option<String> {
    if let Some(reason) = check_hard_blocked_key(raw) {
        return Some(reason);
    }
    if let Some(real) = canonicalize_if_exists(raw) {
        if let Some(reason) = check_hard_blocked_key(&real) {
            return Some(reason);
        }
    }
    None
}

fn canonical_dir_key(raw: &str) -> String {
    if let Some(real) = canonicalize_if_exists(raw) {
        let key = normalize_dir_key(&real);
        if !key.is_empty() {
            return key;
        }
    }
    normalize_dir_key(raw)
}

/// 判断目标路径是否落在任一白名单目录前缀下（先执行硬拦截，且解析符号链接）。
pub fn is_path_in_allowlist(target: &str, allowlist: &[String]) -> bool {
    if is_hard_blocked_path(target).is_some() {
        return false;
    }
    let t = canonical_dir_key(target);
    if t.is_empty() {
        return false;
    }
    for allowed in allowlist {
        let a = canonical_dir_key(allowed);
        if a.is_empty() {
            continue;
        }
        if t == a || t.starts_with(&format!("{a}/")) {
            return true;
        }
    }
    false
}

pub fn default_allowlist_dirs(app: &AppHandle) -> Vec<String> {
    let mut dirs = Vec::new();
    if let Ok(p) = app.path().desktop_dir() {
        dirs.push(p.to_string_lossy().to_string());
    }
    if let Ok(p) = app.path().download_dir() {
        dirs.push(p.to_string_lossy().to_string());
    }
    dirs
}

pub fn effective_allowlist(app: &AppHandle, cfg: &AppConfig) -> Vec<String> {
    let mut list = default_allowlist_dirs(app);
    for d in &cfg.authorized_dirs {
        if !d.trim().is_empty() {
            list.push(d.clone());
        }
    }
    list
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
    fn test_hard_blocked_and_allowlist() {
        assert!(is_hard_blocked_path("C:\\Windows\\System32").is_some());
        assert!(is_hard_blocked_path("\\\\?\\C:\\Windows\\System32").is_some());
        assert!(is_hard_blocked_path("\\\\?\\UNC\\server\\share\\file").is_some());
        assert!(is_hard_blocked_path("\\\\server\\share\\file").is_some());
        assert!(is_hard_blocked_path("\\\\.\\PhysicalDrive0").is_some());
        assert!(is_hard_blocked_path("C:..\\Windows").is_some());
        assert!(is_hard_blocked_path("C:relative\\file").is_some());
        assert!(is_hard_blocked_path("C:\\Users\\demo\\AppData\\Local").is_some());
        assert!(is_hard_blocked_path("D:\\").is_some());
        assert!(is_hard_blocked_path("D:\\YJR\\..\\Windows").is_some());
        assert!(is_hard_blocked_path("D:\\YJR\\项目\\社区A").is_none());
        assert!(is_hard_blocked_path("\\\\?\\D:\\YJR\\项目\\社区A").is_none());

        let allow = vec!["C:\\Users\\demo\\Desktop".to_string(), "D:\\SW_Work".to_string()];
        assert!(is_path_in_allowlist("d:\\sw_work\\23-活动\\计划书.docx", &allow));
        assert!(is_path_in_allowlist("\\\\?\\D:\\SW_Work\\23-活动\\计划书.docx", &allow));
        assert!(!is_path_in_allowlist("d:\\sw_work2\\a.docx", &allow));
        assert!(!is_path_in_allowlist("D:\\Other\\a.docx", &allow));
        assert!(!is_path_in_allowlist("\\\\?\\C:\\Windows\\win.ini", &allow));
    }

    #[cfg(unix)]
    #[test]
    fn test_allowlist_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;
        let base = std::env::temp_dir().join(format!("sw_cfg_sym_{}", std::process::id()));
        let allowed = base.join("allowed");
        let outside = base.join("outside");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&allowed).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let link = allowed.join("escape");
        symlink(&outside, &link).unwrap();
        let allow = vec![allowed.to_string_lossy().to_string()];
        assert!(!is_path_in_allowlist(&link.join("secret.txt").to_string_lossy(), &allow));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_verify_url_origin() {
        assert!(verify_url_origin("https://shegong.me/sw-api/api/v7/inbox", "https://shegong.me").is_ok());
        assert!(verify_url_origin("http://127.0.0.1:8001/api/v7/inbox", "http://127.0.0.1:8001").is_ok());
        assert!(verify_url_origin("https://evil.example/steal", "https://shegong.me").is_err());
        assert!(verify_url_origin("http://shegong.me/downgrade", "https://shegong.me").is_err());
        assert!(verify_url_origin("http://127.0.0.1:9999/other", "http://127.0.0.1:8001").is_err());
    }
}
