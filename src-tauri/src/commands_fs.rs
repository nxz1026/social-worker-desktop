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

/// 记录经由原生文件对话框或 `--send-file` 显式授权读取的本机文件路径及目录（规范化小写键）。
pub struct ApprovedPathsState {
    files: Mutex<HashSet<String>>,
    dirs: Mutex<Vec<String>>,
}

impl ApprovedPathsState {
    pub fn from_paths(paths: &[String]) -> Self {
        let mut files = HashSet::new();
        let mut dirs = Vec::new();
        for p in paths {
            let key = normalize_dir_key(p);
            if key.is_empty() {
                continue;
            }
            if Path::new(p).is_dir() {
                dirs.push(p.clone());
            } else {
                files.insert(key);
            }
        }
        Self {
            files: Mutex::new(files),
            dirs: Mutex::new(dirs),
        }
    }

    pub fn approve(&self, path: &str) {
        let key = normalize_dir_key(path);
        if key.is_empty() {
            return;
        }
        if Path::new(path).is_dir() {
            let mut guard = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.iter().any(|d| normalize_dir_key(d) == key) {
                guard.push(path.to_string());
            }
        } else {
            self.files.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
        }
    }

    pub fn contains(&self, path: &str) -> bool {
        let key = normalize_dir_key(path);
        if self.files.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
            return true;
        }
        let dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        !dirs.is_empty() && is_path_in_allowlist(path, &dirs)
    }
}

pub const MAX_EXPORT_ZIP_BYTES: u64 = 500 * 1024 * 1024;
pub const MAX_DOWNLOAD_FILE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_INBOX_BATCH_FILES: usize = 30;
const SUPPORTED_INBOX_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "heic", "pdf", "docx", "doc", "xlsx", "xls", "mp3", "wav", "m4a",
    "ogg", "txt", "md",
];

fn is_supported_inbox_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower_name = name.to_ascii_lowercase();
    if lower_name.starts_with("~$")
        || lower_name.starts_with('.')
        || lower_name == "thumbs.db"
        || lower_name == ".ds_store"
    {
        return false;
    }
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    SUPPORTED_INBOX_EXTS.contains(&ext.as_str())
}

fn collect_inbox_files_recursive(dir: &Path, out: &mut Vec<PathBuf>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if out.len() >= limit {
            break;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            collect_inbox_files_recursive(&path, out, limit);
        } else if file_type.is_file() && is_supported_inbox_file(&path) {
            out.push(path);
        }
    }
}

/// 流式下载响应体并强制执行大小上限，防止恶意或异常大响应导致 OOM。
pub async fn download_bytes_limited(
    mut resp: reqwest::Response,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes {
            return Err(format!("{label}体积超过上限（{len} > {max_bytes} 字节），已中止下载"));
        }
    }
    let initial_cap = resp
        .content_length()
        .map(|l| l.min(max_bytes).min(8 * 1024 * 1024) as usize)
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("读取{label}内容失败: {e}"))?
    {
        if (buf.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
            return Err(format!("{label}体积超过上限（{max_bytes} 字节），已中止下载"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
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

    let mut allowed_inputs: Vec<String> = Vec::new();
    let mut failed_files: Vec<Value> = Vec::new();
    for raw_path in local_paths {
        if let Err(reason) = verify_readable_local_path(&app, &cfg, &approved, &raw_path) {
            failed_files.push(json!({ "path": raw_path, "reason": reason }));
            continue;
        }
        allowed_inputs.push(raw_path);
    }
    let (read_ok, read_fail) = tokio::task::spawn_blocking(move || {
        let mut ok_list: Vec<(String, Vec<u8>)> = Vec::new();
        let mut fail_list: Vec<Value> = Vec::new();
        let mut expanded: Vec<(String, PathBuf)> = Vec::new();
        for raw_path in allowed_inputs {
            if expanded.len() >= MAX_INBOX_BATCH_FILES {
                break;
            }
            let p = Path::new(&raw_path);
            if p.is_dir() {
                let remaining = MAX_INBOX_BATCH_FILES - expanded.len();
                let mut found = Vec::new();
                collect_inbox_files_recursive(p, &mut found, remaining);
                for f in found {
                    if expanded.len() >= MAX_INBOX_BATCH_FILES {
                        break;
                    }
                    expanded.push((f.to_string_lossy().to_string(), f));
                }
            } else if p.is_file() {
                let pb = p.to_path_buf();
                expanded.push((raw_path, pb));
            } else {
                fail_list.push(json!({ "path": raw_path, "reason": "本地文件不存在" }));
            }
        }
        for (raw_path, p) in expanded {
            let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("file.bin").to_string();
            match fs::read(&p) {
                Ok(bytes) => ok_list.push((fname, bytes)),
                Err(e) => fail_list.push(json!({ "path": raw_path, "reason": format!("读取失败: {e}") })),
            }
        }
        (ok_list, fail_list)
    })
    .await
    .map_err(|e| format!("读取本地文件任务失败: {e}"))?;
    failed_files.extend(read_fail);

    let mut form = Form::new().text("auto_apply", if auto_apply.unwrap_or(true) { "true" } else { "false" });
    let mut uploaded_files: Vec<String> = Vec::new();
    for (fname, bytes) in read_ok {
        form = form.part("files", Part::bytes(bytes).file_name(fname.clone()));
        uploaded_files.push(fname);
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
    let bytes = download_bytes_limited(resp, MAX_EXPORT_ZIP_BYTES, "归档包").await?;
    let dir_c = dir.clone();
    let extracted = tokio::task::spawn_blocking(move || -> Result<usize, String> {
        fs::create_dir_all(&dir_c).map_err(|e| format!("创建目标目录失败: {e}"))?;
        archive::extract_zip_safely(&bytes, &dir_c)
    })
    .await
    .map_err(|e| format!("解压任务异常: {e}"))??;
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
pub async fn sw_list_local_dir(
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
    let entries = tokio::task::spawn_blocking(move || -> Result<Vec<Value>, String> {
        if !resolved.is_dir() {
            return Err(format!("本机目录不存在：{}", resolved.to_string_lossy()));
        }
        let mut items = Vec::new();
        for item in fs::read_dir(&resolved).map_err(|e| format!("读取目录失败: {e}"))?.flatten().take(2000) {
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
            items.push(json!({
                "name": item.file_name().to_string_lossy().to_string(),
                "isDir": is_dir,
                "size": size,
                "modifiedTs": modified_ts,
                "fullPath": path.to_string_lossy().to_string()
            }));
        }
        items.sort_by(|a, b| {
            let da = a.get("isDir").and_then(|v| v.as_bool()).unwrap_or(false);
            let db = b.get("isDir").and_then(|v| v.as_bool()).unwrap_or(false);
            db.cmp(&da).then_with(|| {
                let ta = a.get("modifiedTs").and_then(|v| v.as_u64()).unwrap_or(0);
                let tb = b.get("modifiedTs").and_then(|v| v.as_u64()).unwrap_or(0);
                tb.cmp(&ta)
            })
        });
        items.truncate(100);
        Ok(items)
    })
    .await
    .map_err(|e| format!("扫描目录任务失败: {e}"))??;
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
    let bytes = download_bytes_limited(resp, MAX_DOWNLOAD_FILE_BYTES, "文件").await?;
    let bytes_len = bytes.len();
    let safe_name = crate::office::sanitize_filename(&filename);
    let safe_name_c = safe_name.clone();
    let dir_c = dir.clone();
    let (saved_path, final_name) = tokio::task::spawn_blocking(move || -> Result<(String, String), String> {
        fs::create_dir_all(&dir_c).map_err(|e| format!("创建目标文件夹失败: {e}"))?;
        let target = unique_dest_path(&dir_c, &safe_name_c);
        fs::write(&target, &bytes).map_err(|e| format!("写入本地文件失败: {e}"))?;
        let fname = target.file_name().and_then(|s| s.to_str()).unwrap_or(&safe_name_c).to_string();
        Ok((target.to_string_lossy().to_string(), fname))
    })
    .await
    .map_err(|e| format!("写入文件任务失败: {e}"))??;
    Ok(json!({ "ok": true, "savedPath": saved_path, "dir": dir.to_string_lossy().to_string(), "filename": final_name, "size": bytes_len }))
}

#[tauri::command]
pub async fn sw_authorize_local_dir(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    dir_path: String,
) -> Result<Value, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    let resolved = resolve_local_dir_input(&app, &dir_path)?;
    if !resolved.is_absolute() || !resolved.is_dir() {
        return Err("请指定已存在的绝对目录路径".to_string());
    }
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
        return Ok(json!({ "ok": false, "cancelled": true, "authorizedDirs": cfg_state.get().authorized_dirs }));
    }
    let key = normalize_dir_key(&resolved_str);
    let saved = cfg_state.update(|cfg| {
        if !cfg.authorized_dirs.iter().any(|d| normalize_dir_key(d) == key) {
            cfg.authorized_dirs.push(resolved_str.clone());
        }
    })?;
    Ok(json!({ "ok": true, "authorizedDirs": saved.authorized_dirs }))
}

#[tauri::command]
pub fn sw_reveal_in_explorer(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    approved: State<'_, ApprovedPathsState>,
    path: String,
    open_file: Option<bool>,
) -> Result<OkResult, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    let p = resolve_local_dir_input(&app, path.trim())?;
    let p_str = p.to_string_lossy().to_string();
    verify_readable_local_path(&app, &cfg, &approved, &p_str)?;
    if open_file.unwrap_or(false) {
        if !crate::commands_office::is_safe_open_extension(&p) {
            return Err("出于安全考虑，不允许直接打开该类型的本地文件。".to_string());
        }
        app.opener().open_path(p_str, None::<&str>).map_err(|e| format!("打开文件失败: {e}"))?;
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
