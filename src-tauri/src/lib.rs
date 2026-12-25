mod archive;
mod bridge;
mod config;
mod diagnostics;
mod office;
mod telemetry;

use config::{
    effective_allowlist, is_hard_blocked_path, is_path_in_allowlist, normalize_dir_key,
    origin_of, validate_base_url, verify_url_origin, AppConfig, ConfigState,
};
use diagnostics::{export_diagnostics_file, LogBuffer};
use office::{sha256_hex, split_sub_and_name, workspace_file_path, ActiveEdit, OfficeWatchRegistry, WatchEntry};
use reqwest::multipart::{Form, Part};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, Webview, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::UpdaterExt;
use telemetry::TelemetryState;

pub struct HttpClientState(pub reqwest::Client);

pub fn encode_path_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

struct PendingFilesState(Mutex<Vec<String>>);

/// 记录经由原生文件对话框或 `--send-file` 显式授权读取的本机文件路径（规范化小写键）。
struct ApprovedPathsState(Mutex<HashSet<String>>);

impl ApprovedPathsState {
    fn approve(&self, path: &str) {
        let key = normalize_dir_key(path);
        if !key.is_empty() {
            self.0.lock().unwrap().insert(key);
        }
    }

    fn contains(&self, path: &str) -> bool {
        let key = normalize_dir_key(path);
        self.0.lock().unwrap().contains(&key)
    }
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

fn extract_send_files(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "--send-file" {
            if let Some(p) = iter.next() {
                if !p.trim().is_empty() {
                    out.push(p.trim().to_string());
                }
            }
        } else if let Some(rest) = arg.strip_prefix("--send-file=") {
            if !rest.trim().is_empty() {
                out.push(rest.trim().to_string());
            }
        }
    }
    out
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenFileResult {
    ok: bool,
    watch_id: Option<String>,
    local_path: Option<String>,
    message: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SyncResult {
    ok: bool,
    path: Option<String>,
    backup_path: Option<String>,
    message: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticsResult {
    ok: bool,
    local_log_path: Option<String>,
    message: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PickedFile {
    name: String,
    size: u64,
    path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PickFilesResult {
    ok: bool,
    files: Vec<PickedFile>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OkResult {
    ok: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProbeResult {
    ok: bool,
    base_url: String,
    message: Option<String>,
}

fn verify_caller_origin(webview: &Webview, base_url: &str) -> Result<(), String> {
    let url = webview.url().map_err(|e| format!("无法获取来源地址: {e}"))?;
    let cur = origin_of(url.as_str()).unwrap_or_default();
    let allowed = origin_of(base_url).unwrap_or_default();
    let is_local = cur == "tauri://localhost"
        || cur == "http://tauri.localhost"
        || cur == "https://tauri.localhost";
    if is_local || (!allowed.is_empty() && cur == allowed) {
        Ok(())
    } else {
        Err("已拒绝非受信任来源的桌面接口调用".to_string())
    }
}

fn show_main_and_hash(app: &AppHandle, hash: Option<&str>) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        if let Some(h) = hash {
            let h_json = serde_json::to_string(h).unwrap_or_else(|_| "\"#/dashboard\"".to_string());
            let _ = win.eval(&format!("try {{ location.hash = {h_json}; }} catch (e) {{}}"));
        }
    }
}

fn open_settings_window(app: &AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("settings") {
        let _ = win.show();
        let _ = win.set_focus();
        return Ok(());
    }
    WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("settings.html".into()))
        .title("客户端设置 · 社工工作台")
        .inner_size(520.0, 480.0)
        .resizable(false)
        .center()
        .build()
        .map_err(|e| format!("打开设置窗口失败: {e}"))?;
    Ok(())
}

pub async fn check_for_update(app: &AppHandle, install_if_found: bool) -> Result<Value, String> {
    let tel = app.state::<Arc<TelemetryState>>().inner().clone();
    let updater = app.updater().map_err(|e| format!("初始化更新器失败: {e}"))?;
    match updater.check().await {
        Ok(Some(update)) => {
            let new_ver = update.version.clone();
            tel.enqueue("info", "updater", format!("发现新版本: v{new_ver}"), json!({ "version": new_ver }));
            if install_if_found {
                let _ = app
                    .notification()
                    .builder()
                    .title("发现新版本，正在后台更新")
                    .body(format!("社工工作台 v{new_ver} 下载完成后将自动重启。"))
                    .show();
                update
                    .download_and_install(|_, _| {}, || {})
                    .await
                    .map_err(|e| format!("下载或安装更新失败: {e}"))?;
                tel.enqueue("info", "updater", format!("更新安装完成，即将重启至 v{new_ver}"), json!({}));
                app.restart();
            }
            Ok(json!({ "ok": true, "hasUpdate": true, "version": new_ver }))
        }
        Ok(None) => Ok(json!({ "ok": true, "hasUpdate": false, "version": env!("CARGO_PKG_VERSION") })),
        Err(err) => {
            tel.enqueue("warn", "updater", format!("检查更新失败: {err}"), json!({}));
            Err(format!("检查更新失败: {err}"))
        }
    }
}

#[tauri::command]
fn sw_register_session(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    tel: State<'_, Arc<TelemetryState>>,
    token: String,
) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    tel.set_token(token);
    Ok(OkResult { ok: true })
}

#[tauri::command]
fn sw_client_log(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    tel: State<'_, Arc<TelemetryState>>,
    level: String,
    category: String,
    message: String,
    detail: Option<Value>,
) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    tel.enqueue(&level, &category, message, detail.unwrap_or_else(|| json!({})));
    Ok(OkResult { ok: true })
}

#[tauri::command]
async fn sw_check_update(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
) -> Result<Value, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    check_for_update(&app, true).await
}

#[tauri::command]
fn sw_open_devtools(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        win.open_devtools();
    }
    Ok(OkResult { ok: true })
}

#[tauri::command]
fn sw_get_server_config(
    webview: Webview,
    cfg: State<'_, ConfigState>,
) -> Result<AppConfig, String> {
    let cur = cfg.get();
    verify_caller_origin(&webview, &cur.base_url)?;
    Ok(cur)
}

#[tauri::command]
async fn sw_probe_server(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    http: State<'_, HttpClientState>,
    tel: State<'_, Arc<TelemetryState>>,
) -> Result<ProbeResult, String> {
    let base_url = cfg_state.get().base_url;
    verify_caller_origin(&webview, &base_url)?;
    let probe_url = format!("{}/app/", base_url.trim_end_matches('/'));
    match http.0.get(&probe_url).timeout(Duration::from_secs(6)).send().await {
        Ok(resp) if resp.status().is_success() || resp.status().is_redirection() => {
            tel.enqueue("info", "startup", format!("启动探测成功: {probe_url}"), json!({}));
            Ok(ProbeResult {
                ok: true,
                base_url,
                message: None,
            })
        }
        Ok(resp) => {
            let code = resp.status().as_u16();
            tel.enqueue("warn", "startup", format!("启动探测返回异常状态: {code}"), json!({ "status": code }));
            Ok(ProbeResult {
                ok: false,
                base_url,
                message: Some(format!("服务端暂时不可用（状态码 {code}），请稍后重试。")),
            })
        }
        Err(err) => {
            tel.enqueue("error", "startup", format!("启动探测失败: {err}"), json!({}));
            Ok(ProbeResult {
                ok: false,
                base_url,
                message: Some("暂时连不上服务器，请检查网络或确认服务器地址是否正确。".to_string()),
            })
        }
    }
}

#[tauri::command]
fn sw_set_server_config(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    tel: State<'_, Arc<TelemetryState>>,
    base_url: Option<String>,
    auto_sync_prompt: Option<bool>,
    auto_sync_silent: Option<bool>,
) -> Result<AppConfig, String> {
    let mut next = cfg_state.get();
    verify_caller_origin(&webview, &next.base_url)?;
    let old_base = next.base_url.clone();
    if let Some(raw_url) = base_url {
        next.base_url = validate_base_url(&raw_url)?;
    }
    if let Some(flag) = auto_sync_prompt {
        next.auto_sync_prompt = flag;
    }
    if let Some(flag) = auto_sync_silent {
        next.auto_sync_silent = flag;
    }
    let saved = cfg_state.save(next)?;
    tel.enqueue(
        "info",
        "config",
        format!("已更新配置: base_url={}", saved.base_url),
        json!({}),
    );
    if saved.base_url != old_base {
        if let Some(win) = app.get_webview_window("main") {
            let target = format!("{}/app/#/dashboard", saved.base_url);
            let _ = win.eval(&format!("location.replace({});", serde_json::to_string(&target).unwrap()));
        }
        app.restart();
    }
    Ok(saved)
}

#[tauri::command]
fn sw_open_settings(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
) -> Result<(), String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    open_settings_window(&app)
}

#[tauri::command]
fn sw_navigate_main(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    hash: String,
) -> Result<(), String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    let safe_hash = if hash.starts_with('#') { hash } else { format!("#/{hash}") };
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.set_focus();
        let target = format!("{}/app/{safe_hash}", cfg.base_url);
        let _ = win.eval(&format!("location.replace({});", serde_json::to_string(&target).unwrap()));
    }
    if let Some(s) = app.get_webview_window("settings") {
        let _ = s.close();
    }
    Ok(())
}

fn open_local_file_with_fallback(
    app: &AppHandle,
    local_path: &std::path::Path,
    tel: &TelemetryState,
) -> Result<(), String> {
    let path_str = local_path.to_string_lossy().to_string();
    match app.opener().open_path(&path_str, None::<&str>) {
        Ok(()) => return Ok(()),
        Err(err) => {
            tel.enqueue("warn", "office", format!("opener 打开失败，尝试系统回退: {err}"), json!({}));
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        if std::process::Command::new("explorer")
            .arg(&path_str)
            .spawn()
            .is_ok()
        {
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
async fn sw_open_file(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    http: State<'_, HttpClientState>,
    registry: State<'_, OfficeWatchRegistry>,
    logs: State<'_, Arc<LogBuffer>>,
    tel: State<'_, Arc<TelemetryState>>,
    url: String,
    filename: String,
    project: String,
    activity: String,
    rel_path: String,
    watch_for_sync: bool,
    token: String,
) -> Result<OpenFileResult, String> {
    let cfg = cfg_state.get();
    if let Err(err) = verify_caller_origin(&webview, &cfg.base_url) {
        let caller = webview.url().map(|u| u.to_string()).unwrap_or_default();
        tel.enqueue(
            "error",
            "office",
            format!("sw_open_file 来源校验拒绝: caller={caller}"),
            json!({ "expected": cfg.base_url }),
        );
        return Ok(OpenFileResult {
            ok: false,
            watch_id: None,
            local_path: None,
            message: Some(err),
        });
    }

    if !token.trim().is_empty() {
        tel.set_token(token.clone());
    }
    let full_url = if url.starts_with("http://") || url.starts_with("https://") {
        url
    } else {
        format!("{}/{}", cfg.base_url.trim_end_matches('/'), url.trim_start_matches('/'))
    };
    if let Err(err) = verify_url_origin(&full_url, &cfg.base_url) {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(err) });
    }
    tel.enqueue("info", "office", format!("准备打开本地文档: {filename}"), json!({ "project": project, "activity": activity }));

    let mut req = http.0.get(&full_url).timeout(Duration::from_secs(90));
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            tel.enqueue("error", "office", format!("下载请求失败: {e}"), json!({ "filename": filename }));
            return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(format!("下载文件失败: {e}")) });
        }
    };
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        tel.enqueue("error", "office", format!("下载返回非 2xx 状态: {code}"), json!({ "status": code, "filename": filename }));
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(format!("下载失败（状态码 {code}）")) });
    }
    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            tel.enqueue("error", "office", format!("读取下载内容失败: {e}"), json!({}));
            return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(format!("读取文件内容失败: {e}")) });
        }
    };
    let local_path = workspace_file_path(&app, &project, &activity, &rel_path, &filename);
    if let Err(e) = fs::write(&local_path, &bytes) {
        tel.enqueue("error", "office", format!("写入本地缓存失败: {e}"), json!({}));
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(format!("保存本地临时文件失败: {e}")) });
    }
    let sha = sha256_hex(&bytes);
    tel.enqueue("info", "office", format!("文件已缓存: {filename} ({} bytes)", bytes.len()), json!({}));

    if let Err(msg) = open_local_file_with_fallback(&app, &local_path, &tel) {
        tel.enqueue("error", "office", msg.clone(), json!({ "filename": filename }));
        return Ok(OpenFileResult {
            ok: false,
            watch_id: None,
            local_path: Some(local_path.to_string_lossy().to_string()),
            message: Some(msg),
        });
    }

    let mut watch_id_out = None;
    if watch_for_sync && !project.trim().is_empty() && !activity.trim().is_empty() && !rel_path.trim().is_empty() {
        let wid = sha256_hex(format!("{project}|{activity}|{rel_path}").as_bytes())[..16].to_string();
        let entry = WatchEntry {
            watch_id: wid.clone(),
            local_path: local_path.clone(),
            filename: filename.clone(),
            project,
            activity,
            rel_path,
            last_sha256: sha.clone(),
            base_sha256: sha,
            last_notify_at: None,
            registered_at: Instant::now(),
            sync_url: None,
            kind: "file".to_string(),
        };
        if let Err(e) = registry.register(app.clone(), entry, Arc::clone(&logs)) {
            tel.enqueue("warn", "office", format!("注册文件修改监听失败: {e}"), json!({}));
        } else {
            watch_id_out = Some(wid);
        }
    }

    Ok(OpenFileResult {
        ok: true,
        watch_id: watch_id_out,
        local_path: Some(local_path.to_string_lossy().to_string()),
        message: None,
    })
}

#[tauri::command]
async fn sw_open_deliverable(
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
    token: String,
) -> Result<OpenFileResult, String> {
    let cfg = cfg_state.get();
    if let Err(err) = verify_caller_origin(&webview, &cfg.base_url) {
        return Ok(OpenFileResult {
            ok: false,
            watch_id: None,
            local_path: None,
            message: Some(err),
        });
    }
    if !token.trim().is_empty() {
        tel.set_token(token.clone());
    }
    let full_dl = if download_url.starts_with("http://") || download_url.starts_with("https://") {
        download_url
    } else if !download_url.trim().is_empty() {
        format!("{}/{}", cfg.base_url.trim_end_matches('/'), download_url.trim_start_matches('/'))
    } else {
        format!(
            "{}/sw-api/api/v7/assets/{}/download",
            cfg.base_url.trim_end_matches('/'),
            encode_path_segment(&asset_id)
        )
    };
    let resolved_sync_url = if sync_url.trim().is_empty() {
        format!(
            "{}/sw-api/api/v7/units/{}/deliverables/{}/wps-sync",
            cfg.base_url.trim_end_matches('/'),
            encode_path_segment(&unit_id),
            encode_path_segment(&deliverable_key)
        )
    } else if sync_url.starts_with("http://") || sync_url.starts_with("https://") {
        sync_url
    } else {
        format!("{}/{}", cfg.base_url.trim_end_matches('/'), sync_url.trim_start_matches('/'))
    };
    if let Err(err) = verify_url_origin(&full_dl, &cfg.base_url) {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(err) });
    }
    if let Err(err) = verify_url_origin(&resolved_sync_url, &cfg.base_url) {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(err) });
    }
    tel.enqueue(
        "info",
        "office",
        format!("准备打开 v7 交付物: {filename}"),
        json!({ "unit_id": unit_id, "deliverable_key": deliverable_key, "asset_id": asset_id }),
    );
    let mut req = http.0.get(&full_dl).timeout(Duration::from_secs(90));
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return Ok(OpenFileResult {
                ok: false,
                watch_id: None,
                local_path: None,
                message: Some(format!("下载交付物失败: {e}")),
            });
        }
    };
    if !resp.status().is_success() {
        return Ok(OpenFileResult {
            ok: false,
            watch_id: None,
            local_path: None,
            message: Some(format!("下载交付物失败（HTTP {}）", resp.status().as_u16())),
        });
    }
    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            return Ok(OpenFileResult {
                ok: false,
                watch_id: None,
                local_path: None,
                message: Some(format!("读取交付物内容失败: {e}")),
            });
        }
    };
    let local_path = workspace_file_path(&app, &project_id, &unit_id, &deliverable_key, &filename);
    if let Err(e) = fs::write(&local_path, &bytes) {
        return Ok(OpenFileResult {
            ok: false,
            watch_id: None,
            local_path: None,
            message: Some(format!("写入本地缓存失败: {e}")),
        });
    }
    let sha = sha256_hex(&bytes);
    if let Err(msg) = open_local_file_with_fallback(&app, &local_path, &tel) {
        return Ok(OpenFileResult {
            ok: false,
            watch_id: None,
            local_path: Some(local_path.to_string_lossy().to_string()),
            message: Some(msg),
        });
    }
    let base_sha = if !expected_sha256.trim().is_empty() {
        expected_sha256.trim().to_string()
    } else {
        sha.clone()
    };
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
        sync_url: Some(resolved_sync_url),
        kind: "deliverable".to_string(),
    };
    let mut watch_id_out = None;
    if let Err(e) = registry.register(app.clone(), entry, Arc::clone(&logs)) {
        tel.enqueue("warn", "office", format!("注册交付物监听失败: {e}"), json!({}));
    } else {
        watch_id_out = Some(wid);
    }
    Ok(OpenFileResult {
        ok: true,
        watch_id: watch_id_out,
        local_path: Some(local_path.to_string_lossy().to_string()),
        message: None,
    })
}

#[tauri::command]
async fn sw_open_excel_sync(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    http: State<'_, HttpClientState>,
    registry: State<'_, OfficeWatchRegistry>,
    logs: State<'_, Arc<LogBuffer>>,
    tel: State<'_, Arc<TelemetryState>>,
    download_url: String,
    import_url: String,
    filename: String,
    project: String,
    activity: String,
    kind: String,
    token: String,
) -> Result<OpenFileResult, String> {
    let cfg = cfg_state.get();
    if let Err(err) = verify_caller_origin(&webview, &cfg.base_url) {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(err) });
    }
    if !token.trim().is_empty() {
        tel.set_token(token.clone());
    }
    let full_dl = if download_url.starts_with("http://") || download_url.starts_with("https://") {
        download_url
    } else {
        format!("{}/{}", cfg.base_url.trim_end_matches('/'), download_url.trim_start_matches('/'))
    };
    let full_import = if import_url.starts_with("http://") || import_url.starts_with("https://") {
        import_url.clone()
    } else {
        format!("{}/{}", cfg.base_url.trim_end_matches('/'), import_url.trim_start_matches('/'))
    };
    if let Err(err) = verify_url_origin(&full_dl, &cfg.base_url) {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(err) });
    }
    if let Err(err) = verify_url_origin(&full_import, &cfg.base_url) {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(err) });
    }
    let mut req = http.0.get(&full_dl).timeout(Duration::from_secs(60));
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = req.send().await.map_err(|e| format!("下载表格失败: {e}"))?;
    if !resp.status().is_success() {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(format!("下载表格失败（HTTP {}）", resp.status().as_u16())) });
    }
    let bytes = resp.bytes().await.map_err(|e| format!("读取表格失败: {e}"))?;
    let local_path = workspace_file_path(&app, &project, &activity, &format!("excel-{kind}"), &filename);
    fs::write(&local_path, &bytes).map_err(|e| format!("写入本地表格失败: {e}"))?;
    let sha = sha256_hex(&bytes);
    if let Err(msg) = open_local_file_with_fallback(&app, &local_path, &tel) {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(msg) });
    }
    let wid = sha256_hex(format!("excel|{project}|{activity}|{kind}").as_bytes())[..16].to_string();
    let entry = WatchEntry {
        watch_id: wid.clone(),
        local_path: local_path.clone(),
        filename,
        project,
        activity,
        rel_path: format!("excel-{kind}"),
        last_sha256: sha.clone(),
        base_sha256: sha,
        last_notify_at: None,
        registered_at: Instant::now(),
        sync_url: Some(import_url),
        kind,
    };
    let _ = registry.register(app.clone(), entry, Arc::clone(&logs));
    Ok(OpenFileResult {
        ok: true,
        watch_id: Some(wid),
        local_path: Some(local_path.to_string_lossy().to_string()),
        message: None,
    })
}

#[tauri::command]
async fn sw_open_print_pdf(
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
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(err) });
    }
    let full_url = if url.starts_with("http://") || url.starts_with("https://") {
        url
    } else {
        format!("{}/{}", cfg.base_url.trim_end_matches('/'), url.trim_start_matches('/'))
    };
    if let Err(err) = verify_url_origin(&full_url, &cfg.base_url) {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(err) });
    }
    let mut req = http.0.get(&full_url).timeout(Duration::from_secs(90));
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = req.send().await.map_err(|e| format!("转换/下载 PDF 失败: {e}"))?;
    if !resp.status().is_success() {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(format!("转换 PDF 失败（HTTP {}）", resp.status().as_u16())) });
    }
    let bytes = resp.bytes().await.map_err(|e| format!("读取 PDF 失败: {e}"))?;
    let local_path = workspace_file_path(&app, "print", "pdf", "cache", &filename);
    fs::write(&local_path, &bytes).map_err(|e| format!("保存 PDF 失败: {e}"))?;
    if let Err(msg) = open_local_file_with_fallback(&app, &local_path, &tel) {
        return Ok(OpenFileResult { ok: false, watch_id: None, local_path: None, message: Some(msg) });
    }
    Ok(OpenFileResult {
        ok: true,
        watch_id: None,
        local_path: Some(local_path.to_string_lossy().to_string()),
        message: None,
    })
}

#[tauri::command]
fn sw_get_active_edits(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    registry: State<'_, OfficeWatchRegistry>,
) -> Result<Vec<ActiveEdit>, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    Ok(registry.active_edits())
}

#[tauri::command]
fn sw_take_pending_files(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    pending: State<'_, PendingFilesState>,
) -> Result<Value, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    let mut guard = pending.0.lock().unwrap();
    let paths: Vec<String> = guard.drain(..).collect();
    Ok(json!({ "ok": true, "paths": paths }))
}

#[tauri::command]
fn sw_peek_pending_files(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    pending: State<'_, PendingFilesState>,
) -> Result<Value, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    let guard = pending.0.lock().unwrap();
    Ok(json!({ "ok": true, "paths": guard.clone() }))
}

#[tauri::command]
fn sw_clear_pending_files(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    pending: State<'_, PendingFilesState>,
) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    pending.0.lock().unwrap().clear();
    Ok(OkResult { ok: true })
}

#[tauri::command]
async fn sw_upload_local_file(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    approved: State<'_, ApprovedPathsState>,
    http: State<'_, HttpClientState>,
    project: String,
    activity: String,
    local_path: String,
    sub: Option<String>,
    token: String,
) -> Result<SyncResult, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    if let Err(reason) = verify_readable_local_path(&app, &cfg, &approved, &local_path) {
        return Ok(SyncResult { ok: false, path: None, backup_path: None, message: Some(reason) });
    }
    let path = std::path::Path::new(&local_path);
    if !path.is_file() {
        return Ok(SyncResult { ok: false, path: None, backup_path: None, message: Some("本地文件不存在".to_string()) });
    }
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("file").to_string();
    let target_sub = sub.unwrap_or_default().trim().to_string();
    let bytes = fs::read(path).map_err(|e| format!("读取本地文件失败: {e}"))?;
    let upload_url = format!(
        "{}/sw-api/api/projects/{}/activities/{}/upload",
        cfg.base_url.trim_end_matches('/'),
        encode_path_segment(&project),
        encode_path_segment(&activity),
    );
    let mut form = Form::new().text("sub", target_sub.clone());
    if target_sub.is_empty() {
        form = form.text("auto_classify", "true");
    }
    form = form.part("file", Part::bytes(bytes).file_name(fname));
    let mut req = http.0.post(&upload_url).timeout(Duration::from_secs(120)).multipart(form);
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = req.send().await.map_err(|e| format!("上传失败: {e}"))?;
    let status = resp.status();
    let val: Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        let msg = val.get("detail").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Ok(SyncResult { ok: false, path: None, backup_path: None, message: Some(msg) });
    }
    Ok(SyncResult {
        ok: true,
        path: val.get("path").and_then(|v| v.as_str()).map(|s| s.to_string()),
        backup_path: None,
        message: None,
    })
}

#[tauri::command]
async fn sw_upload_to_inbox(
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
        return Ok(json!({
            "ok": false,
            "count": 0,
            "uploadedFiles": [],
            "failedFiles": [],
            "message": "未提供待上传的本地文件"
        }));
    }
    let resolved_url = match inbox_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(u) if u.starts_with("http://") || u.starts_with("https://") => u.to_string(),
        Some(u) => format!("{}/{}", cfg.base_url.trim_end_matches('/'), u.trim_start_matches('/')),
        None => format!(
            "{}/sw-api/api/v7/units/{}/inbox",
            cfg.base_url.trim_end_matches('/'),
            encode_path_segment(&unit_id)
        ),
    };
    verify_url_origin(&resolved_url, &cfg.base_url)?;
    let mut form = Form::new().text(
        "auto_apply",
        if auto_apply.unwrap_or(true) { "true" } else { "false" },
    );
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
        let fname = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.bin")
            .to_string();
        match fs::read(p) {
            Ok(bytes) => {
                form = form.part("files", Part::bytes(bytes).file_name(fname.clone()));
                uploaded_files.push(fname);
            }
            Err(e) => {
                failed_files.push(json!({ "path": raw_path, "reason": format!("读取失败: {e}") }));
            }
        }
    }
    if uploaded_files.is_empty() {
        return Ok(json!({
            "ok": false,
            "count": 0,
            "uploadedFiles": [],
            "failedFiles": failed_files,
            "message": "没有可上传的有效本地文件"
        }));
    }
    let mut req = http
        .0
        .post(&resolved_url)
        .timeout(Duration::from_secs(180))
        .multipart(form);
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = req.send().await.map_err(|e| format!("投喂收件箱失败: {e}"))?;
    let status = resp.status();
    let code = status.as_u16();
    let val: Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        let msg = archive::extract_error_message(code, &val);
        return Ok(json!({
            "ok": false,
            "count": 0,
            "projectId": project_id,
            "unitId": unit_id,
            "uploadedFiles": [],
            "failedFiles": failed_files,
            "data": val,
            "message": msg
        }));
    }
    Ok(json!({
        "ok": true,
        "count": uploaded_files.len(),
        "projectId": project_id,
        "unitId": unit_id,
        "uploadedFiles": uploaded_files,
        "failedFiles": failed_files,
        "data": val,
        "message": null
    }))
}

#[tauri::command]
async fn sw_export_unit_to_local_dir(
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
    let dir = resolve_local_dir_input(&app, &dest_dir)?;
    let dir_str = dir.to_string_lossy().to_string();
    if let Some(reason) = is_hard_blocked_path(&dir_str) {
        return Err(reason);
    }
    let allowlist = effective_allowlist(&app, &cfg);
    if !is_path_in_allowlist(&dir_str, &allowlist) {
        return Ok(json!({
            "ok": false,
            "needsAuth": true,
            "suggestedDir": dir_str,
            "targetDir": dir_str
        }));
    }
    let resolved_url = match zip_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(u) if u.starts_with("http://") || u.starts_with("https://") => u.to_string(),
        Some(u) => format!("{}/{}", cfg.base_url.trim_end_matches('/'), u.trim_start_matches('/')),
        None => format!(
            "{}/sw-api/api/v7/units/{}/export-zip",
            cfg.base_url.trim_end_matches('/'),
            encode_path_segment(&unit_id)
        ),
    };
    verify_url_origin(&resolved_url, &cfg.base_url)?;
    let _ = force;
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
    Ok(json!({
        "ok": true,
        "dir": dir_str,
        "extractedFiles": extracted
    }))
}

#[tauri::command]
async fn sw_sync_modified_file(
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    http: State<'_, HttpClientState>,
    registry: State<'_, OfficeWatchRegistry>,
    tel: State<'_, Arc<TelemetryState>>,
    watch_id: String,
    token: String,
) -> Result<SyncResult, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    if !token.trim().is_empty() {
        tel.set_token(token.clone());
    }

    let entry = registry
        .get(&watch_id)
        .ok_or_else(|| "未找到该文件的本地编辑记录".to_string())?;
    let bytes = fs::read(&entry.local_path).map_err(|e| format!("读取本地文件失败: {e}"))?;
    if entry.sync_url.is_some() {
        return match office::upload_entry_bytes(&http.0, &cfg.base_url, &entry, &bytes, &token).await {
            Ok(val) => {
                let next_sha = val
                    .pointer("/asset/sha256")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| sha256_hex(&bytes));
                registry.update_hash(&watch_id, next_sha);
                tel.enqueue("info", "office", format!("已同步本地修改回工作台: {}", entry.filename), json!({}));
                Ok(SyncResult {
                    ok: true,
                    path: val.pointer("/asset/id").and_then(|v| v.as_str()).map(|s| s.to_string()),
                    backup_path: None,
                    message: None,
                })
            }
            Err(err) => {
                let level = if err.is_conflict { "warn" } else { "error" };
                tel.enqueue(level, "office", format!("同步上传失败: {}", err.message), json!({ "filename": entry.filename, "conflict": err.is_conflict }));
                Ok(SyncResult { ok: false, path: None, backup_path: None, message: Some(err.message) })
            }
        };
    }
    let (sub, upload_name) = split_sub_and_name(&entry.rel_path, &entry.filename);

    let upload_url = format!(
        "{}/sw-api/api/projects/{}/activities/{}/upload",
        cfg.base_url.trim_end_matches('/'),
        encode_path_segment(&entry.project),
        encode_path_segment(&entry.activity),
    );

    let part = Part::bytes(bytes.clone()).file_name(upload_name);
    let form = Form::new()
        .text("sub", sub)
        .text("overwrite", "true")
        .part("file", part);

    let mut req = http.0.post(&upload_url).timeout(Duration::from_secs(120)).multipart(form);
    if !token.trim().is_empty() {
        req = req.header("x-token", token.trim());
    }
    let resp = req.send().await.map_err(|e| format!("同步上传失败: {e}"))?;
    let status = resp.status();
    let val: Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        let msg = val
            .get("detail")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("同步失败（状态码 {}）", status.as_u16()));
        tel.enqueue("error", "office", format!("同步上传失败: {msg}"), json!({ "filename": entry.filename }));
        return Ok(SyncResult { ok: false, path: None, backup_path: None, message: Some(msg) });
    }

    registry.update_hash(&watch_id, sha256_hex(&bytes));
    tel.enqueue("info", "office", format!("已同步本地修改回工作台: {}", entry.filename), json!({}));
    Ok(SyncResult {
        ok: true,
        path: val.get("path").and_then(|v| v.as_str()).map(|s| s.to_string()),
        backup_path: val.get("backup_path").and_then(|v| v.as_str()).map(|s| s.to_string()),
        message: None,
    })
}

#[tauri::command]
fn sw_notify(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    title: String,
    body: String,
    _route: String,
) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    let _ = app.notification().builder().title(&title).body(&body).show();
    Ok(OkResult { ok: true })
}

#[tauri::command]
async fn sw_pick_files(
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
            app_c
                .dialog()
                .file()
                .blocking_pick_folder()
                .into_iter()
                .collect::<Vec<_>>()
        } else {
            app_c
                .dialog()
                .file()
                .blocking_pick_files()
                .unwrap_or_default()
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
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            files.push(PickedFile {
                name,
                size,
                path: path_str,
            });
        }
    }
    Ok(PickFilesResult { ok: true, files })
}

/// 将 "desktop" / "downloads" / 空串解析为系统对应目录，其余返回规范路径。
fn resolve_local_dir_input(app: &AppHandle, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("desktop") {
        return app
            .path()
            .desktop_dir()
            .map_err(|e| format!("获取桌面目录失败: {e}"));
    }
    if trimmed.eq_ignore_ascii_case("downloads") {
        return app
            .path()
            .download_dir()
            .map_err(|e| format!("获取下载目录失败: {e}"));
    }
    Ok(PathBuf::from(trimmed))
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
    if trimmed.is_empty() {
        "未命名文件".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 若目标文件已存在，自动加 (1)/(2)/... 序号，绝不静默覆盖用户本地文件。
fn unique_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(filename);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(filename);
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
    for i in 1..1000 {
        let next_name = if ext.is_empty() {
            format!("{stem}({i})")
        } else {
            format!("{stem}({i}).{ext}")
        };
        let next = dir.join(next_name);
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{}_{}", chrono::Utc::now().timestamp(), filename))
}

#[tauri::command]
fn sw_list_local_dir(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    dir_path: String,
    force: Option<bool>,
) -> Result<serde_json::Value, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    let resolved = resolve_local_dir_input(&app, &dir_path)?;
    let resolved_str = resolved.to_string_lossy().to_string();
    if let Some(reason) = is_hard_blocked_path(&resolved_str) {
        return Err(reason);
    }
    let allowlist = effective_allowlist(&app, &cfg);
    let _ = force;
    if !is_path_in_allowlist(&resolved_str, &allowlist) {
        return Ok(json!({
            "ok": false,
            "needsAuth": true,
            "suggestedDir": resolved_str,
            "resolvedPath": resolved_str
        }));
    }
    if !resolved.is_dir() {
        return Err(format!("本机目录不存在：{resolved_str}"));
    }
    let mut entries = Vec::new();
    let rd = fs::read_dir(&resolved).map_err(|e| format!("读取目录失败: {e}"))?;
    for item in rd.flatten().take(120) {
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
        let name = item.file_name().to_string_lossy().to_string();
        entries.push(json!({
            "name": name,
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
    Ok(json!({
        "ok": true,
        "dir": resolved_str,
        "entries": entries
    }))
}

#[tauri::command]
async fn sw_save_file_to_local(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    http: State<'_, HttpClientState>,
    download_url: String,
    dest_dir: String,
    filename: String,
    token: String,
    force: Option<bool>,
) -> Result<serde_json::Value, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    let dir = resolve_local_dir_input(&app, &dest_dir)?;
    let dir_str = dir.to_string_lossy().to_string();
    if let Some(reason) = is_hard_blocked_path(&dir_str) {
        return Err(reason);
    }
    let allowlist = effective_allowlist(&app, &cfg);
    let _ = force;
    if !is_path_in_allowlist(&dir_str, &allowlist) {
        return Ok(json!({
            "ok": false,
            "needsAuth": true,
            "suggestedDir": dir_str,
            "targetDir": dir_str
        }));
    }
    let full_url = if download_url.starts_with("http://") || download_url.starts_with("https://") {
        download_url
    } else {
        format!("{}/{}", cfg.base_url.trim_end_matches('/'), download_url.trim_start_matches('/'))
    };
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
    let final_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&safe_name)
        .to_string();
    Ok(json!({
        "ok": true,
        "savedPath": target.to_string_lossy().to_string(),
        "dir": dir_str,
        "filename": final_name,
        "size": bytes.len()
    }))
}

#[tauri::command]
async fn sw_authorize_local_dir(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    dir_path: String,
) -> Result<serde_json::Value, String> {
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
        app_c
            .dialog()
            .message(msg)
            .title("确认授权本地目录")
            .buttons(MessageDialogButtons::OkCancel)
            .blocking_show()
    })
    .await
    .map_err(|e| format!("弹出授权确认框失败: {e}"))?;
    if !confirmed {
        return Ok(json!({
            "ok": false,
            "cancelled": true,
            "authorizedDirs": cfg.authorized_dirs
        }));
    }
    let key = normalize_dir_key(&resolved_str);
    if !cfg.authorized_dirs.iter().any(|d| normalize_dir_key(d) == key) {
        cfg.authorized_dirs.push(resolved_str);
        cfg = cfg_state.save(cfg)?;
    }
    Ok(json!({
        "ok": true,
        "authorizedDirs": cfg.authorized_dirs
    }))
}

#[tauri::command]
fn sw_reveal_in_explorer(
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
    let p = PathBuf::from(trimmed);
    if open_file.unwrap_or(false) {
        app.opener()
            .open_path(p.to_string_lossy().to_string(), None::<&str>)
            .map_err(|e| format!("打开文件失败: {e}"))?;
        return Ok(OkResult { ok: true });
    }
    #[cfg(target_os = "windows")]
    {
        if p.is_file() {
            std::process::Command::new("explorer")
                .arg(format!("/select,{}", p.to_string_lossy()))
                .spawn()
                .map_err(|e| format!("打开资源管理器失败: {e}"))?;
        } else {
            std::process::Command::new("explorer")
                .arg(p.to_string_lossy().to_string())
                .spawn()
                .map_err(|e| format!("打开文件夹失败: {e}"))?;
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let target = if p.is_file() {
            p.parent().unwrap_or(&p).to_path_buf()
        } else {
            p
        };
        let _ = app.opener().open_path(target.to_string_lossy().to_string(), None::<&str>);
    }
    Ok(OkResult { ok: true })
}

#[tauri::command]
fn sw_export_diagnostics(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    registry: State<'_, OfficeWatchRegistry>,
    logs: State<'_, Arc<LogBuffer>>,
    tel: State<'_, Arc<TelemetryState>>,
) -> Result<DiagnosticsResult, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    tel.trigger_flush();
    let path = export_diagnostics_file(&app, &cfg.base_url, registry.count(), &logs)?;
    let _ = app.opener().open_path(path.parent().unwrap_or(&path).to_string_lossy().to_string(), None::<&str>);
    Ok(DiagnosticsResult {
        ok: true,
        local_log_path: Some(path.to_string_lossy().to_string()),
        message: Some("诊断日志已导出（不包含任何账号密码或令牌）".to_string()),
    })
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let open_dash = MenuItem::with_id(app, "open_dash", "打开今日工作台", true, None::<&str>)?;
    let open_cp = MenuItem::with_id(app, "open_cp", "打开 AI 助手", true, None::<&str>)?;
    let open_latest = MenuItem::with_id(app, "open_latest", "打开最新提醒", true, None::<&str>)?;
    let open_cfg = MenuItem::with_id(app, "open_cfg", "服务器与同步设置", true, None::<&str>)?;
    let check_upd = MenuItem::with_id(app, "check_upd", "检查更新", true, None::<&str>)?;
    let export_log = MenuItem::with_id(app, "export_log", "导出诊断日志", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open_dash, &open_cp, &open_latest, &open_cfg, &check_upd, &export_log, &quit])?;

    let mut builder = TrayIconBuilder::new().menu(&menu).tooltip("社工工作台");
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder
        .on_menu_event(|app, ev| match ev.id.as_ref() {
            "open_dash" => show_main_and_hash(app, Some("#/dashboard")),
            "open_cp" => {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.unminimize();
                    let _ = win.set_focus();
                    let _ = win.eval("try { if (typeof window.SW_OPEN_COPILOT === 'function') window.SW_OPEN_COPILOT(); else location.hash = '#/copilot'; } catch (e) {}");
                }
            }
            "open_latest" => {
                let route = app.state::<Arc<TelemetryState>>().last_event_route();
                show_main_and_hash(app, route.as_deref().or(Some("#/dashboard")));
            }
            "open_cfg" => {
                let _ = open_settings_window(app);
            }
            "check_upd" => {
                let app_c = app.clone();
                tauri::async_runtime::spawn(async move {
                    match check_for_update(&app_c, true).await {
                        Ok(v) if v.get("hasUpdate").and_then(|x| x.as_bool()) == Some(false) => {
                            let _ = app_c
                                .notification()
                                .builder()
                                .title("已是最新版本")
                                .body(format!("当前版本 v{}", env!("CARGO_PKG_VERSION")))
                                .show();
                        }
                        Err(e) => {
                            let _ = app_c
                                .notification()
                                .builder()
                                .title("检查更新失败")
                                .body(&e)
                                .show();
                        }
                        _ => {}
                    }
                });
            }
            "export_log" => {
                let cfg = app.state::<ConfigState>().get();
                let count = app.state::<OfficeWatchRegistry>().count();
                let logs = app.state::<Arc<LogBuffer>>();
                if let Ok(path) = export_diagnostics_file(app, &cfg.base_url, count, &logs) {
                    let _ = app.opener().open_path(
                        path.parent().unwrap_or(&path).to_string_lossy().to_string(),
                        None::<&str>,
                    );
                }
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, ev| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                show_main_and_hash(tray.app_handle(), None);
            }
        })
        .build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            let files = extract_send_files(&args);
            let approved = app.state::<ApprovedPathsState>();
            for f in &files {
                approved.approve(f);
            }
            show_main_and_hash(app, None);
            if !files.is_empty() {
                let _ = app.emit_to("main", "sw-host:external-files", json!({ "paths": files }));
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let init_args: Vec<String> = std::env::args().collect();
            let init_files = extract_send_files(&init_args);
            let cfg_state = ConfigState::load(app.handle());
            let init_cfg = cfg_state.get();
            let logs = Arc::new(LogBuffer::new());
            let tel = Arc::new(TelemetryState::new(Arc::clone(&logs)));
            tel.enqueue(
                "info",
                "startup",
                format!("启动桌面客户端 v{} ({})", env!("CARGO_PKG_VERSION"), init_cfg.client_id),
                json!({ "base_url": init_cfg.base_url }),
            );
            let shared_client = reqwest::Client::builder()
                .timeout(Duration::from_secs(90))
                .build()
                .unwrap_or_default();
            app.manage(HttpClientState(shared_client));
            app.manage(cfg_state);
            app.manage(OfficeWatchRegistry::new());
            app.manage(logs);
            app.manage(tel);
            let init_approved: HashSet<String> = init_files
                .iter()
                .map(|p| normalize_dir_key(p))
                .filter(|s| !s.is_empty())
                .collect();
            app.manage(PendingFilesState(Mutex::new(init_files)));
            app.manage(ApprovedPathsState(Mutex::new(init_approved)));
            office::cleanup_stale_workspace(app.handle());

            let allowed_origin = origin_of(&init_cfg.base_url).unwrap_or_default();
            let app_for_nav = app.handle().clone();
            let script = bridge::build_init_script(&init_cfg.base_url, env!("CARGO_PKG_VERSION"));
            let _main_win = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("社工工作台")
                .inner_size(1340.0, 860.0)
                .min_inner_size(960.0, 640.0)
                .center()
                .resizable(true)
                .initialization_script(&script)
                .on_navigation(move |url| {
                    let s = url.as_str();
                    let cur_origin = origin_of(s).unwrap_or_default();
                    let is_local = cur_origin == "tauri://localhost"
                        || cur_origin == "http://tauri.localhost"
                        || cur_origin == "https://tauri.localhost";
                    if is_local || (!allowed_origin.is_empty() && cur_origin == allowed_origin) {
                        return true;
                    }
                    if url.scheme() == "http" || url.scheme() == "https" {
                        let _ = app_for_nav.opener().open_url(s, None::<&str>);
                        return false;
                    }
                    true
                })
                .build()?;

            let _ = setup_tray(app.handle());
            telemetry::spawn_telemetry_loops(app.handle().clone());
            office::spawn_edit_state_loop(app.handle().clone());

            // 启动 8 秒后静默检查一次更新
            let app_upd = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(8)).await;
                let _ = check_for_update(&app_upd, true).await;
            });
            Ok(())
        })
        .on_window_event(|win, ev| {
            if win.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = ev {
                    api.prevent_close();
                    let _ = win.hide();
                    let app = win.app_handle();
                    let cfg_state = app.state::<ConfigState>();
                    let mut cfg = cfg_state.get();
                    if !cfg.tray_close_hint_shown {
                        cfg.tray_close_hint_shown = true;
                        let _ = cfg_state.save(cfg);
                        let _ = app
                            .notification()
                            .builder()
                            .title("社工工作台仍在后台运行")
                            .body("已最小化到右下角托盘，继续为您保持 WPS 自动同步与飞书提醒。")
                            .show();
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            sw_register_session,
            sw_client_log,
            sw_check_update,
            sw_open_devtools,
            sw_get_server_config,
            sw_probe_server,
            sw_set_server_config,
            sw_open_settings,
            sw_navigate_main,
            sw_open_file,
            sw_open_deliverable,
            sw_open_excel_sync,
            sw_open_print_pdf,
            sw_get_active_edits,
            sw_upload_local_file,
            sw_upload_to_inbox,
            sw_export_unit_to_local_dir,
            sw_take_pending_files,
            sw_peek_pending_files,
            sw_clear_pending_files,
            sw_sync_modified_file,
            sw_notify,
            sw_pick_files,
            sw_list_local_dir,
            sw_save_file_to_local,
            sw_authorize_local_dir,
            sw_reveal_in_explorer,
            sw_export_diagnostics,
        ])
        .run(tauri::generate_context!())
        .expect("启动社工工作台桌面客户端失败");
}
