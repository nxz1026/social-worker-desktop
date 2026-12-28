use crate::config::{
    effective_allowlist, is_hard_blocked_path, is_path_in_allowlist, verify_url_origin, ConfigState,
};
use crate::diagnostics::LogBuffer;
use crate::office::{sha256_hex, workspace_file_path, ActiveEdit, OfficeWatchRegistry, WatchEntry};
use crate::telemetry::TelemetryState;
use crate::{encode_path_segment, resolve_api_url, verify_caller_origin, HttpClientState, OkResult};
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, State, Webview};
use tauri_plugin_opener::OpenerExt;

pub struct PendingFilesState(pub Mutex<Vec<String>>);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenFileResult {
    pub ok: bool,
    pub watch_id: Option<String>,
    pub local_path: Option<String>,
    pub message: Option<String>,
}

impl OpenFileResult {
    fn err(msg: impl Into<String>) -> Self {
        Self { ok: false, watch_id: None, local_path: None, message: Some(msg.into()) }
    }
}

fn open_local_file_with_fallback(app: &AppHandle, local_path: &Path, tel: &TelemetryState) -> Result<(), String> {
    let path_str = local_path.to_string_lossy().to_string();
    match app.opener().open_path(&path_str, None::<&str>) {
        Ok(()) => return Ok(()),
        Err(err) => tel.enqueue("warn", "office", format!("opener 打开失败，尝试系统回退: {err}"), json!({})),
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        if std::process::Command::new("explorer").arg(&path_str).spawn().is_ok() {
            tel.enqueue("info", "office", "已通过 Windows explorer 回退打开本地文件", json!({}));
            return Ok(());
        }
        if std::process::Command::new("cmd")
            .args(["/C", "start", "", &path_str])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .is_ok()
        {
            tel.enqueue("info", "office", "已通过 Windows start 回退打开本地文件", json!({}));
            return Ok(());
        }
    }
    Err(format!("无法拉起本地 WPS/Word 打开文件：{path_str}"))
}

#[tauri::command]
pub async fn sw_open_deliverable(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    http: State<'_, HttpClientState>,
    registry: State<'_, OfficeWatchRegistry>,
    logs: State<'_, Arc<LogBuffer>>,
    tel: State<'_, Arc<TelemetryState>>,
    unit_id: String,
    project_id: String,
    deliverable_key: String,
    asset_id: String,
    download_url: String,
    sync_url: String,
    filename: String,
    expected_sha256: String,
    local_project_dir: Option<String>,
    activity_subdir: Option<String>,
    token: String,
) -> Result<OpenFileResult, String> {
    let cfg = cfg_state.get();
    if let Err(err) = verify_caller_origin(&webview, &cfg.base_url) {
        return Ok(OpenFileResult::err(err));
    }
    if !token.trim().is_empty() {
        tel.set_token(token.clone());
    }
    let dl_fallback = format!("/sw-api/api/v7/assets/{}/download", encode_path_segment(&asset_id));
    let sync_fallback = format!(
        "/sw-api/api/v7/units/{}/deliverables/{}/wps-sync",
        encode_path_segment(&unit_id),
        encode_path_segment(&deliverable_key),
    );
    let full_dl = resolve_api_url(&cfg.base_url, Some(&download_url), &dl_fallback);
    let resolved_sync_url = resolve_api_url(&cfg.base_url, Some(&sync_url), &sync_fallback);
    if let Err(err) = verify_url_origin(&full_dl, &cfg.base_url) {
        return Ok(OpenFileResult::err(err));
    }
    if let Err(err) = verify_url_origin(&resolved_sync_url, &cfg.base_url) {
        return Ok(OpenFileResult::err(err));
    }
    tel.enqueue("info", "office", format!("准备打开 v7 交付物: {filename}"), json!({ "unit_id": unit_id, "deliverable_key": deliverable_key, "asset_id": asset_id }));
    let mut req = http.0.get(&full_dl).timeout(Duration::from_secs(90));
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => return Ok(OpenFileResult::err(format!("下载交付物失败: {e}"))),
    };
    if !resp.status().is_success() {
        return Ok(OpenFileResult::err(format!("下载交付物失败（HTTP {}）", resp.status().as_u16())));
    }
    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => return Ok(OpenFileResult::err(format!("读取交付物内容失败: {e}"))),
    };
    let custom_dir = local_project_dir.as_deref().unwrap_or("").trim();
    let local_path = if !custom_dir.is_empty() {
        let allowlist = effective_allowlist(&app, &cfg);
        let deny_reason = if let Some(reason) = is_hard_blocked_path(custom_dir) {
            Some(reason)
        } else if !is_path_in_allowlist(custom_dir, &allowlist) {
            Some("目标目录不在授权白名单内".to_string())
        } else {
            None
        };
        if let Some(reason) = deny_reason {
            tel.enqueue(
                "warn",
                "office",
                format!("拒绝写入非授权目录，已回退到工作区缓存: {reason}"),
                json!({ "dir": custom_dir }),
            );
            workspace_file_path(&app, &project_id, &unit_id, &deliverable_key, &filename)
        } else {
            let dir = std::path::PathBuf::from(custom_dir);
            let sub = activity_subdir.as_deref().unwrap_or("").trim();
            let target_dir = if !sub.is_empty() {
                dir.join(crate::office::sanitize_filename(sub))
            } else {
                dir
            };
            let _ = fs::create_dir_all(&target_dir);
            target_dir.join(crate::office::sanitize_filename(&filename))
        }
    } else {
        workspace_file_path(&app, &project_id, &unit_id, &deliverable_key, &filename)
    };
    if let Err(e) = fs::write(&local_path, &bytes) {
        return Ok(OpenFileResult::err(format!("写入本地缓存失败: {e}")));
    }
    let sha = sha256_hex(&bytes);
    if let Err(msg) = open_local_file_with_fallback(&app, &local_path, &tel) {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: Some(local_path.to_string_lossy().to_string()), message: Some(msg) });
    }
    let base_sha = if !expected_sha256.trim().is_empty() { expected_sha256.trim().to_string() } else { sha.clone() };
    let wid = sha256_hex(format!("dlv|{unit_id}|{deliverable_key}").as_bytes())[..16].to_string();
    let entry = WatchEntry {
        watch_id: wid.clone(),
        local_path: local_path.clone(),
        filename,
        project: project_id,
        activity: unit_id,
        rel_path: deliverable_key,
        last_sha256: sha,
        base_sha256: base_sha,
        last_notify_at: None,
        registered_at: Instant::now(),
        sync_url: resolved_sync_url,
    };
    let watch_id_out = match registry.register(app.clone(), entry, Arc::clone(&logs)) {
        Ok(()) => Some(wid),
        Err(e) => {
            tel.enqueue("warn", "office", format!("注册交付物监听失败: {e}"), json!({}));
            None
        }
    };
    Ok(OpenFileResult { ok: true, watch_id: watch_id_out, local_path: Some(local_path.to_string_lossy().to_string()), message: None })
}

#[tauri::command]
pub async fn sw_open_print_pdf(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    http: State<'_, HttpClientState>,
    tel: State<'_, Arc<TelemetryState>>,
    url: String,
    filename: String,
    token: String,
) -> Result<OpenFileResult, String> {
    let cfg = cfg_state.get();
    if let Err(err) = verify_caller_origin(&webview, &cfg.base_url) {
        return Ok(OpenFileResult::err(err));
    }
    let full_url = resolve_api_url(&cfg.base_url, Some(&url), "");
    if let Err(err) = verify_url_origin(&full_url, &cfg.base_url) {
        return Ok(OpenFileResult::err(err));
    }
    let mut req = http.0.get(&full_url).timeout(Duration::from_secs(90));
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = req.send().await.map_err(|e| format!("转换/下载 PDF 失败: {e}"))?;
    if !resp.status().is_success() {
        return Ok(OpenFileResult::err(format!("转换 PDF 失败（HTTP {}）", resp.status().as_u16())));
    }
    let bytes = resp.bytes().await.map_err(|e| format!("读取 PDF 失败: {e}"))?;
    let local_path = workspace_file_path(&app, "print", "pdf", "cache", &filename);
    fs::write(&local_path, &bytes).map_err(|e| format!("保存 PDF 失败: {e}"))?;
    if let Err(msg) = open_local_file_with_fallback(&app, &local_path, &tel) {
        return Ok(OpenFileResult::err(msg));
    }
    Ok(OpenFileResult { ok: true, watch_id: None, local_path: Some(local_path.to_string_lossy().to_string()), message: None })
}

#[tauri::command]
pub fn sw_get_active_edits(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    registry: State<'_, OfficeWatchRegistry>,
) -> Result<Vec<ActiveEdit>, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    Ok(registry.active_edits())
}

#[tauri::command]
pub fn sw_peek_pending_files(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    pending: State<'_, PendingFilesState>,
) -> Result<Value, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    let guard = pending.0.lock().unwrap_or_else(|e| e.into_inner());
    Ok(json!({ "ok": true, "paths": guard.clone() }))
}

#[tauri::command]
pub fn sw_clear_pending_files(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    pending: State<'_, PendingFilesState>,
) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    pending.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    Ok(OkResult { ok: true })
}
