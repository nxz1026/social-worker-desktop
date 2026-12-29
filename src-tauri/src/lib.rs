mod archive;
mod bridge;
mod commands_fs;
mod commands_office;
mod config;
mod diagnostics;
mod office;
mod pet;
mod telemetry;
mod tray;

pub use pet::emit_pet_state;

use commands_fs::ApprovedPathsState;
use commands_office::PendingFilesState;
use config::{origin_of, validate_base_url, AppConfig, ConfigState};
use diagnostics::{export_diagnostics_file, LogBuffer};
use office::OfficeWatchRegistry;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State, Webview, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use telemetry::TelemetryState;
use tray::{check_for_update, open_settings_window, setup_tray, show_main_and_hash};

static TRAY_READY: AtomicBool = AtomicBool::new(false);

pub struct HttpClientState(pub reqwest::Client);

pub fn encode_path_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(*b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn resolve_api_url(base_url: &str, raw: Option<&str>, fallback_path: &str) -> String {
    let candidate = raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(fallback_path);
    if candidate.starts_with("http://") || candidate.starts_with("https://") {
        candidate.to_string()
    } else {
        format!("{}/{}", base_url.trim_end_matches('/'), candidate.trim_start_matches('/'))
    }
}

pub fn verify_caller_origin(webview: &Webview, base_url: &str) -> Result<(), String> {
    let url = webview.url().map_err(|e| format!("无法获取来源地址: {e}"))?;
    let cur = origin_of(url.as_str()).unwrap_or_default();
    let allowed = origin_of(base_url).unwrap_or_default();
    let is_local = cur == "tauri://localhost" || cur == "http://tauri.localhost" || cur == "https://tauri.localhost";
    if is_local || (!allowed.is_empty() && cur == allowed) {
        Ok(())
    } else {
        Err("已拒绝非受信任来源的桌面接口调用".to_string())
    }
}

fn extract_send_files(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "--send-file" {
            if let Some(p) = iter.next().filter(|s| !s.trim().is_empty()) {
                out.push(p.trim().to_string());
            }
        } else if let Some(rest) = arg.strip_prefix("--send-file=").filter(|s| !s.trim().is_empty()) {
            out.push(rest.trim().to_string());
        }
    }
    out
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OkResult {
    pub ok: bool,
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
struct ProbeResult {
    ok: bool,
    base_url: String,
    message: Option<String>,
}

#[tauri::command]
fn sw_register_session(webview: Webview, cfg_state: State<'_, ConfigState>, tel: State<'_, Arc<TelemetryState>>, token: String) -> Result<OkResult, String> {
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
async fn sw_check_update(app: AppHandle, webview: Webview, cfg_state: State<'_, ConfigState>) -> Result<Value, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    check_for_update(&app, true).await
}

#[tauri::command]
fn sw_open_devtools(app: AppHandle, webview: Webview, cfg_state: State<'_, ConfigState>) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        win.open_devtools();
    }
    Ok(OkResult { ok: true })
}

#[tauri::command]
fn sw_get_server_config(webview: Webview, cfg: State<'_, ConfigState>) -> Result<AppConfig, String> {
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
            Ok(ProbeResult { ok: true, base_url, message: None })
        }
        Ok(resp) => {
            let code = resp.status().as_u16();
            tel.enqueue("warn", "startup", format!("启动探测返回异常状态: {code}"), json!({ "status": code }));
            Ok(ProbeResult { ok: false, base_url, message: Some(format!("服务端暂时不可用（状态码 {code}），请稍后重试。")) })
        }
        Err(err) => {
            tel.enqueue("error", "startup", format!("启动探测失败: {err}"), json!({}));
            Ok(ProbeResult { ok: false, base_url, message: Some("暂时连不上服务器，请检查网络或确认服务器地址是否正确。".to_string()) })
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
    tel.enqueue("info", "config", format!("已更新配置: base_url={}", saved.base_url), json!({}));
    if saved.base_url != old_base {
        // 延迟触发重启，确保当前 IPC 响应能完整返回前端
        let app_c = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            app_c.restart();
        });
    }
    Ok(saved)
}

#[tauri::command]
async fn sw_open_settings(app: AppHandle, webview: Webview, cfg_state: State<'_, ConfigState>) -> Result<(), String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    open_settings_window(&app)
}

#[tauri::command]
fn sw_navigate_main(app: AppHandle, webview: Webview, cfg_state: State<'_, ConfigState>, hash: String) -> Result<(), String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    let safe_hash = if hash.starts_with('#') { hash } else { format!("#/{hash}") };
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.set_focus();
        let target = format!("{}/app/{safe_hash}", cfg.base_url);
        let encoded = serde_json::to_string(&target).unwrap_or_else(|_| "\"#/dashboard\"".to_string());
        let _ = win.eval(&format!("location.replace({encoded});"));
    }
    if let Some(s) = app.get_webview_window("settings") {
        let _ = s.close();
    }
    Ok(())
}

#[tauri::command]
fn sw_notify(app: AppHandle, webview: Webview, cfg_state: State<'_, ConfigState>, title: String, body: String, _route: String) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    let _ = app.notification().builder().title(&title).body(&body).show();
    Ok(OkResult { ok: true })
}

#[tauri::command]
async fn sw_export_diagnostics(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    tel: State<'_, Arc<TelemetryState>>,
) -> Result<DiagnosticsResult, String> {
    let cfg = cfg_state.get();
    verify_caller_origin(&webview, &cfg.base_url)?;
    tel.trigger_flush();
    let app_c = app.clone();
    let base_url = cfg.base_url.clone();
    let path = tokio::task::spawn_blocking(move || {
        let reg = app_c.state::<OfficeWatchRegistry>();
        let logs = app_c.state::<Arc<LogBuffer>>();
        export_diagnostics_file(&app_c, &base_url, reg.count(), &logs)
    })
    .await
    .map_err(|e| format!("导出诊断日志任务失败: {e}"))??;
    let _ = app.opener().open_path(path.parent().unwrap_or(&path).to_string_lossy().to_string(), None::<&str>);
    Ok(DiagnosticsResult {
        ok: true,
        local_log_path: Some(path.to_string_lossy().to_string()),
        message: Some("诊断日志已导出（不包含任何账号密码或令牌）".to_string()),
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            let files = extract_send_files(&args);
            if !files.is_empty() {
                let approved = app.state::<ApprovedPathsState>();
                for f in &files {
                    approved.approve(f);
                }
                let pending = app.state::<PendingFilesState>();
                pending.0.lock().unwrap_or_else(|e| e.into_inner()).extend(files.clone());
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
            let init_files = extract_send_files(&std::env::args().collect::<Vec<_>>());
            let cfg_state = ConfigState::load(app.handle());
            let init_cfg = cfg_state.get();
            let logs = Arc::new(LogBuffer::new());
            let tel = Arc::new(TelemetryState::new(Arc::clone(&logs)));
            tel.enqueue("info", "startup", format!("启动桌面客户端 v{} ({})", env!("CARGO_PKG_VERSION"), init_cfg.client_id), json!({ "base_url": init_cfg.base_url }));
            // 仅允许同源重定向，防止携带 x-token 的请求被 30x 跳转到第三方域名导致令牌泄露
            let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    return attempt.error("重定向次数过多");
                }
                let next_origin = origin_of(attempt.url().as_str());
                let prev_origin = attempt
                    .previous()
                    .last()
                    .and_then(|u| origin_of(u.as_str()));
                if next_origin.is_some() && next_origin == prev_origin {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            });
            let shared_client = reqwest::Client::builder()
                .redirect(redirect_policy)
                .timeout(Duration::from_secs(90))
                .build()
                .unwrap_or_default();
            app.manage(HttpClientState(shared_client));
            app.manage(cfg_state);
            app.manage(OfficeWatchRegistry::new());
            app.manage(logs);
            app.manage(tel);
            app.manage(ApprovedPathsState::from_paths(&init_files));
            app.manage(PendingFilesState(Mutex::new(init_files)));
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
                    if url.as_str() == "about:blank" {
                        return true;
                    }
                    let cur_origin = origin_of(url.as_str()).unwrap_or_default();
                    let is_local = cur_origin == "tauri://localhost" || cur_origin == "http://tauri.localhost" || cur_origin == "https://tauri.localhost";
                    if is_local || (!allowed_origin.is_empty() && cur_origin == allowed_origin) {
                        return true;
                    }
                    if url.scheme() == "http" || url.scheme() == "https" {
                        let _ = app_for_nav.opener().open_url(url.as_str(), None::<&str>);
                    }
                    false
                })
                .build()?;

            let tray_ok = setup_tray(app.handle()).is_ok();
            TRAY_READY.store(tray_ok, Ordering::SeqCst);
            if !tray_ok {
                app.state::<Arc<LogBuffer>>()
                    .push("[warn/tray] 系统托盘初始化失败，关闭主窗口将直接退出");
            }
            if init_cfg.show_pet {
                let _ = pet::ensure_pet_window(app.handle());
            }
            telemetry::spawn_telemetry_loops(app.handle().clone());
            office::spawn_edit_state_loop(app.handle().clone());

            let app_upd = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(8)).await;
                let _ = check_for_update(&app_upd, true).await;
            });
            Ok(())
        })
        .on_window_event(|win, ev| {
            if win.label() == "pet" {
                match ev {
                    WindowEvent::Focused(false) => {
                        let _ = win.emit("sw-host:pet-blur", json!({}));
                    }
                    WindowEvent::DragDrop(tauri::DragDropEvent::Enter { .. }) => {
                        emit_pet_state(win.app_handle(), "thinking", "松手就帮你收好材料～");
                    }
                    WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) => {
                        let strs: Vec<String> = paths.iter().map(|p| p.to_string_lossy().to_string()).filter(|s| !s.is_empty()).collect();
                        if !strs.is_empty() {
                            let app = win.app_handle();
                            let approved = app.state::<ApprovedPathsState>();
                            for s in &strs {
                                approved.approve(s);
                            }
                            {
                                let pending = app.state::<PendingFilesState>();
                                pending.0.lock().unwrap_or_else(|e| e.into_inner()).extend(strs.clone());
                            }
                            show_main_and_hash(app, None);
                            let _ = app.emit_to("main", "sw-host:external-files", json!({ "paths": strs }));
                            emit_pet_state(app, "celebrate", "收到材料啦，快去归档吧 ✨");
                        }
                    }
                    _ => {}
                }
            } else if win.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = ev {
                    if !TRAY_READY.load(Ordering::SeqCst) {
                        return;
                    }
                    api.prevent_close();
                    let _ = win.hide();
                    let app = win.app_handle();
                    let cfg_state = app.state::<ConfigState>();
                    let was_shown = cfg_state.get().tray_close_hint_shown;
                    if !was_shown {
                        let _ = cfg_state.update(|c| c.tray_close_hint_shown = true);
                        let _ = app.notification().builder().title("社工工作台仍在后台运行").body("已最小化到右下角托盘，继续为您保持 WPS 自动同步与飞书提醒。").show();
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
            sw_notify,
            sw_export_diagnostics,
            commands_office::sw_open_deliverable,
            commands_office::sw_open_print_pdf,
            commands_office::sw_get_active_edits,
            commands_office::sw_peek_pending_files,
            commands_office::sw_clear_pending_files,
            commands_fs::sw_upload_to_inbox,
            commands_fs::sw_export_unit_to_local_dir,
            commands_fs::sw_pick_files,
            commands_fs::sw_list_local_dir,
            commands_fs::sw_save_file_to_local,
            commands_fs::sw_authorize_local_dir,
            commands_fs::sw_reveal_in_explorer,
            pet::sw_pet_start_drag,
            pet::sw_pet_set_visible,
            pet::sw_pet_set_state,
            pet::sw_pet_open_main,
            pet::sw_pet_quit,
        ])
        .run(tauri::generate_context!())
        .expect("启动社工工作台桌面客户端失败");
}
