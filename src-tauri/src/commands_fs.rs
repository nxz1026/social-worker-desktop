use crate::archive;
use crate::config::{
    effective_allowlist, is_hard_blocked_path, is_path_in_allowlist, normalize_dir_key,
    verify_url_origin, AppConfig, ConfigState,
};
use crate::{encode_path_segment, resolve_api_url, verify_caller_origin, HttpClientState, OkResult};
use reqwest::multipart::{Form, Part};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager, State, Webview};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

/// 记录经由原生文件对话框或 `--send-file` 显式授权读取的本机文件路径（规范化小写键）。
pub struct ApprovedPathsState(Mutex<HashSet<String>>);

impl ApprovedPathsState {
    pub fn from_paths(paths: &[String]) -> Self {
        let set: HashSet<String> = paths
            .iter()
            .map(|p| normalize_dir_key(p))
            .filter(|s| !s.is_empty())
            .collect();
        Self(Mutex::new(set))
    }

    pub fn approve(&self, path: &str) {
        let key = normalize_dir_key(path);
        if !key.is_empty() {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
        }
    }

    pub fn contains(&self, path: &str) -> bool {
        let key = normalize_dir_key(path);
        self.0.lock().unwrap_or_else(|e| e.into_inner()).contains(&key)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickedFile {
    name: String,
    size: u64,
    path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickFilesResult {
    ok: bool,
    files: Vec<PickedFile>,
}

fn verify_readable_local_path(
    app: &AppHandle,
    cfg: &AppConfig,
    approved: &ApprovedPathsState,
    raw_path: &str,
) -> Result<(), String> {
    if let Some(reason) = is_hard_blocked_path(raw_path) {
        return Err(reason);
    }
    let allowlist = effective_allowlist(app, cfg);
    if is_path_in_allowlist(raw_path, &allowlist) || approved.contains(raw_path) {
        Ok(())
    } else {
        Err("出于安全考虑，未授权读取该本地路径；请通过文件选择器选中或先授权其所在目录。".to_string())
    }
}

fn resolve_local_dir_input(app: &AppHandle, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("desktop") {
        return app.path().desktop_dir().map_err(|e| format!("获取桌面目录失败: {e}"));
    }
    if trimmed.eq_ignore_ascii_case("downloads") {
        return app.path().download_dir().map_err(|e| format!("获取下载目录失败: {e}"));
    }
    Ok(PathBuf::from(trimmed))
}

fn check_allowlisted_dir(app: &AppHandle, cfg: &AppConfig, dest_dir: &str) -> Result<Result<PathBuf, Value>, String> {
    let dir = resolve_local_dir_input(app, dest_dir)?;
    let dir_str = dir.to_string_lossy().to_string();
    if let Some(reason) = is_hard_blocked_path(&dir_str) {
        return Err(reason);
    }
    let allowlist = effective_allowlist(app, cfg);
    if !is_path_in_allowlist(&dir_str, &allowlist) {
        return Ok(Err(json!({
            "ok": false,
            "needsAuth": true,
            "suggestedDir": dir_str,
            "targetDir": dir_str
        })));
    }
    Ok(Ok(dir))
}

fn sanitize_local_filename(raw: &str) -> String {
    let base = raw.trim().replace(['\\', '/'], "_");
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() { "未命名文件".to_string() } else { trimmed.to_string() }
}

fn unique_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(filename);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(filename);
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
    for i in 1..1000 {
        let next_name = if ext.is_empty() { format!("{stem}({i})") } else { format!("{stem}({i}).{ext}") };
        let next = dir.join(next_name);
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{}_{}", chrono::Utc::now().timestamp(), filename))
}

#[tauri::command]
pub async fn sw_upload_to_inbox(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    approved: State<'_, ApprovedPathsState>,
    http: State<'_, HttpClientState>,
    project_id: String,
    unit_id: String,
    local_paths: Vec<String>,
    inbox_url: Option<String>,
    auto_apply: Option<bool>,
    token: String,
) -> Result<Value, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    if local_paths.is_empty() {
        return Ok(json!({ "ok": false, "count": 0, "uploadedFiles": [], "failedFiles": [], "message": "未提供待上传的本地文件" }));
    }
    let fallback = format!("/sw-api/api/v7/units/{}/inbox", encode_path_segment(&unit_id));
    let resolved_url = resolve_api_url(&cfg.base_url, inbox_url.as_deref(), &fallback);
    verify_url_origin(&resolved_url, &cfg.base_url)?;

    let mut form = Form::new().text("auto_apply", if auto_apply.unwrap_or(true) { "true" } else { "false" });
    let mut uploaded_files: Vec<String> = Vec::new();
    let mut failed_files: Vec<Value> = Vec::new();
    for raw_path in local_paths {
        if let Err(reason) = verify_readable_local_path(&app, &cfg, &approved, &raw_path) {
            failed_files.push(json!({ "path": raw_path, "reason": reason }));
            continue;
        }
        let p = Path::new(&raw_path);
        if !p.is_file() {
            failed_files.push(json!({ "path": raw_path, "reason": "本地文件不存在" }));
            continue;
        }
        let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("file.bin").to_string();
        match fs::read(p) {
            Ok(bytes) => {
                form = form.part("files", Part::bytes(bytes).file_name(fname.clone()));
                uploaded_files.push(fname);
            }
            Err(e) => failed_files.push(json!({ "path": raw_path, "reason": format!("读取失败: {e}") })),
        }
    }
    if uploaded_files.is_empty() {
        return Ok(json!({ "ok": false, "count": 0, "uploadedFiles": [], "failedFiles": failed_files, "message": "没有可上传的有效本地文件" }));
    }
    let mut req = http.0.post(&resolved_url).timeout(Duration::from_secs(180)).multipart(form);
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = req.send().await.map_err(|e| format!("投喂收件箱失败: {e}"))?;
    let status = resp.status();
    let val: Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        let msg = archive::extract_error_message(status.as_u16(), &val);
        return Ok(json!({ "ok": false, "count": 0, "projectId": project_id, "unitId": unit_id, "uploadedFiles": [], "failedFiles": failed_files, "data": val, "message": msg }));
    }
    Ok(json!({ "ok": true, "count": uploaded_files.len(), "projectId": project_id, "unitId": unit_id, "uploadedFiles": uploaded_files, "failedFiles": failed_files, "data": val, "message": null }))
}

#[tauri::command]
pub async fn sw_export_unit_to_local_dir(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    http: State<'_, HttpClientState>,
    unit_id: String,
    zip_url: Option<String>,
    dest_dir: String,
    token: String,
    force: Option<bool>,
) -> Result<Value, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    let _ = force;
    let dir = match check_allowlisted_dir(&app, &cfg, &dest_dir)? {
        Ok(d) => d,
        Err(needs_auth) => return Ok(needs_auth),
    };
    let fallback = format!("/sw-api/api/v7/units/{}/export-zip", encode_path_segment(&unit_id));
    let resolved_url = resolve_api_url(&cfg.base_url, zip_url.as_deref(), &fallback);
    verify_url_origin(&resolved_url, &cfg.base_url)?;
    let mut req = http.0.get(&resolved_url).timeout(Duration::from_secs(180));
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = req.send().await.map_err(|e| format!("下载归档包失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载归档包失败（HTTP {}）", resp.status().as_u16()));
    }
    let bytes = resp.bytes().await.map_err(|e| format!("读取归档包失败: {e}"))?;
    fs::create_dir_all(&dir).map_err(|e| format!("创建目标目录失败: {e}"))?;
    let extracted = archive::extract_zip_safely(&bytes, &dir)?;
    Ok(json!({ "ok": true, "dir": dir.to_string_lossy().to_string(), "extractedFiles": extracted }))
}

#[tauri::command]
pub async fn sw_pick_files(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    approved: State<'_, ApprovedPathsState>,
    mode: String,
    _accept: Vec<String>,
) -> Result<PickFilesResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    let app_c = app.clone();
    let mode_c = mode.clone();
    let picked = tokio::task::spawn_blocking(move || {
        if mode_c == "folder" {
            app_c.dialog().file().blocking_pick_folder().into_iter().collect::<Vec<_>>()
        } else {
            app_c.dialog().file().blocking_pick_files().unwrap_or_default()
        }
    })
    .await
    .map_err(|e| format!("打开文件选择器失败: {e}"))?;

    let mut files = Vec::new();
    for p in picked {
        if let Ok(path) = p.into_path() {
            let path_str = path.to_string_lossy().to_string();
            approved.approve(&path_str);
            let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            files.push(PickedFile { name, size, path: path_str });
        }
    }
    Ok(PickFilesResult { ok: true, files })
}

#[tauri::command]
pub fn sw_list_local_dir(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    dir_path: String,
    force: Option<bool>,
) -> Result<Value, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    let _ = force;
    let resolved = match check_allowlisted_dir(&app, &cfg, &dir_path)? {
        Ok(d) => d,
        Err(mut needs_auth) => {
            if let Some(m) = needs_auth.as_object_mut() {
                if let Some(s) = m.get("suggestedDir").cloned() {
                    m.insert("resolvedPath".to_string(), s);
                }
            }
            return Ok(needs_auth);
        }
    };
    let resolved_str = resolved.to_string_lossy().to_string();
    if !resolved.is_dir() {
        return Err(format!("本机目录不存在：{resolved_str}"));
    }
    let mut entries = Vec::new();
    for item in fs::read_dir(&resolved).map_err(|e| format!("读取目录失败: {e}"))?.flatten().take(120) {
        let path = item.path();
        let meta = item.metadata().ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = if is_dir { 0 } else { meta.as_ref().map(|m| m.len()).unwrap_or(0) };
        let modified_ts = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        entries.push(json!({
            "name": item.file_name().to_string_lossy().to_string(),
            "isDir": is_dir,
            "size": size,
            "modifiedTs": modified_ts,
            "fullPath": path.to_string_lossy().to_string()
        }));
    }
    entries.sort_by(|a, b| {
        let da = a.get("isDir").and_then(|v| v.as_bool()).unwrap_or(false);
        let db = b.get("isDir").and_then(|v| v.as_bool()).unwrap_or(false);
        db.cmp(&da).then_with(|| {
            let ta = a.get("modifiedTs").and_then(|v| v.as_u64()).unwrap_or(0);
            let tb = b.get("modifiedTs").and_then(|v| v.as_u64()).unwrap_or(0);
            tb.cmp(&ta)
        })
    });
    entries.truncate(100);
    Ok(json!({ "ok": true, "dir": resolved_str, "entries": entries }))
}

#[tauri::command]
pub async fn sw_save_file_to_local(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    http: State<'_, HttpClientState>,
    download_url: String,
    dest_dir: String,
    filename: String,
    token: String,
    force: Option<bool>,
) -> Result<Value, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    let _ = force;
    let dir = match check_allowlisted_dir(&app, &cfg, &dest_dir)? {
        Ok(d) => d,
        Err(needs_auth) => return Ok(needs_auth),
    };
    let full_url = resolve_api_url(&cfg.base_url, Some(&download_url), "");
    verify_url_origin(&full_url, &cfg.base_url)?;
    let mut req = http.0.get(&full_url).timeout(Duration::from_secs(120));
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = req.send().await.map_err(|e| format!("下载文件失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载失败（HTTP {}）", resp.status().as_u16()));
    }
    let bytes = resp.bytes().await.map_err(|e| format!("读取文件内容失败: {e}"))?;
    fs::create_dir_all(&dir).map_err(|e| format!("创建目标文件夹失败: {e}"))?;
    let safe_name = sanitize_local_filename(&filename);
    let target = unique_dest_path(&dir, &safe_name);
    fs::write(&target, &bytes).map_err(|e| format!("写入本地文件失败: {e}"))?;
    let final_name = target.file_name().and_then(|s| s.to_str()).unwrap_or(&safe_name).to_string();
    Ok(json!({ "ok": true, "savedPath": target.to_string_lossy().to_string(), "dir": dir.to_string_lossy().to_string(), "filename": final_name, "size": bytes.len() }))
}

#[tauri::command]
pub async fn sw_authorize_local_dir(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    dir_path: String,
) -> Result<Value, String> {
    let mut cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    let resolved = resolve_local_dir_input(&app, &dir_path)?;
    let resolved_str = resolved.to_string_lossy().to_string();
    if let Some(reason) = is_hard_blocked_path(&resolved_str) {
        return Err(reason);
    }
    let app_c = app.clone();
    let msg = format!("是否授权社工工作台读写以下本地目录？\n\n{resolved_str}");
    let confirmed = tokio::task::spawn_blocking(move || {
        use tauri_plugin_dialog::MessageDialogButtons;
        app_c.dialog().message(msg).title("确认授权本地目录").buttons(MessageDialogButtons::OkCancel).blocking_show()
    })
    .await
    .map_err(|e| format!("弹出授权确认框失败: {e}"))?;
    if !confirmed {
        return Ok(json!({ "ok": false, "cancelled": true, "authorizedDirs": cfg.authorized_dirs }));
    }
    let key = normalize_dir_key(&resolved_str);
    if !cfg.authorized_dirs.iter().any(|d| normalize_dir_key(d) == key) {
        cfg.authorized_dirs.push(resolved_str);
        cfg = cfg_state.save(cfg)?;
    }
    Ok(json!({ "ok": true, "authorizedDirs": cfg.authorized_dirs }))
}

#[tauri::command]
pub fn sw_reveal_in_explorer(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    path: String,
    open_file: Option<bool>,
) -> Result<OkResult, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    let trimmed = path.trim();
    if let Some(reason) = is_hard_blocked_path(trimmed) {
        return Err(reason);
    }
    let p = resolve_local_dir_input(&app, trimmed)?;
    if open_file.unwrap_or(false) {
        app.opener().open_path(p.to_string_lossy().to_string(), None::<&str>).map_err(|e| format!("打开文件失败: {e}"))?;
        return Ok(OkResult { ok: true });
    }
    #[cfg(target_os = "windows")]
    {
        if p.is_file() {
            std::process::Command::new("explorer").arg(format!("/select,{}", p.to_string_lossy())).spawn().map_err(|e| format!("打开资源管理器失败: {e}"))?;
        } else {
            std::process::Command::new("explorer").arg(p.to_string_lossy().to_string()).spawn().map_err(|e| format!("打开文件夹失败: {e}"))?;
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let target = if p.is_file() { p.parent().unwrap_or(&p).to_path_buf() } else { p };
        let _ = app.opener().open_path(target.to_string_lossy().to_string(), None::<&str>);
    }
    Ok(OkResult { ok: true })
}
