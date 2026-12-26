use crate::config::ConfigState;
use crate::diagnostics::{export_diagnostics_file, LogBuffer};
use crate::office::OfficeWatchRegistry;
use crate::pet::ensure_pet_window;
use crate::telemetry::TelemetryState;
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::UpdaterExt;

pub fn show_main_and_hash(app: &AppHandle, hash: Option<&str>) {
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

pub fn open_settings_window(app: &AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("settings") {
        let _ = win.unminimize();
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

pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let open_dash = MenuItem::with_id(app, "open_dash", "打开今日工作台", true, None::<&str>)?;
    let open_cp = MenuItem::with_id(app, "open_cp", "打开 AI 助手", true, None::<&str>)?;
    let toggle_pet = MenuItem::with_id(app, "toggle_pet", "显示 / 隐藏桌宠", true, None::<&str>)?;
    let open_latest = MenuItem::with_id(app, "open_latest", "打开最新提醒", true, None::<&str>)?;
    let open_cfg = MenuItem::with_id(app, "open_cfg", "服务器与同步设置", true, None::<&str>)?;
    let check_upd = MenuItem::with_id(app, "check_upd", "检查更新", true, None::<&str>)?;
    let export_log = MenuItem::with_id(app, "export_log", "导出诊断日志", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open_dash, &open_cp, &toggle_pet, &open_latest, &open_cfg, &check_upd, &export_log, &quit])?;

    let tray_icon = tauri::include_image!("icons/tray-icon.png");
    TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("社工工作台")
        .icon(tray_icon)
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
            "toggle_pet" => {
                let app_c = app.clone();
                tauri::async_runtime::spawn(async move {
                    let cfg_state = app_c.state::<ConfigState>();
                    let mut cfg = cfg_state.get();
                    let next = !cfg.show_pet;
                    cfg.show_pet = next;
                    let _ = cfg_state.save(cfg);
                    if next {
                        let _ = ensure_pet_window(&app_c);
                    } else if let Some(win) = app_c.get_webview_window("pet") {
                        let _ = win.hide();
                    }
                });
            }
            "open_latest" => {
                let route = app.state::<Arc<TelemetryState>>().last_event_route();
                show_main_and_hash(app, route.as_deref().or(Some("#/dashboard")));
            }
            "open_cfg" => {
                let app_c = app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = open_settings_window(&app_c);
                });
            }
            "check_upd" => {
                let app_c = app.clone();
                tauri::async_runtime::spawn(async move {
                    match check_for_update(&app_c, true).await {
                        Ok(v) if v.get("hasUpdate").and_then(|x| x.as_bool()) == Some(false) => {
                            let _ = app_c.notification().builder().title("已是最新版本").body(format!("当前版本 v{}", env!("CARGO_PKG_VERSION"))).show();
                        }
                        Err(e) => {
                            let _ = app_c.notification().builder().title("检查更新失败").body(&e).show();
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
                    let _ = app.opener().open_path(path.parent().unwrap_or(&path).to_string_lossy().to_string(), None::<&str>);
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
