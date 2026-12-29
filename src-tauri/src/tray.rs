use crate::config::ConfigState;
use crate::pet::ensure_pet_window;
use crate::telemetry::TelemetryState;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::UpdaterExt;

static UPDATING: AtomicBool = AtomicBool::new(false);

struct ResetGuard;

impl ResetGuard {
    fn acquire() -> Option<Self> {
        UPDATING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| ResetGuard)
    }
}

impl Drop for ResetGuard {
    fn drop(&mut self) {
        UPDATING.store(false, Ordering::SeqCst);
    }
}

pub fn show_main_and_hash(app: &AppHandle, hash: Option<&str>) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        if let Some(h) = hash {
            let safe_hash = if h.starts_with('#') {
                h.to_string()
            } else {
                format!("#/{h}")
            };
            let is_local_shell = win
                .url()
                .ok()
                .and_then(|u| crate::config::origin_of(u.as_str()))
                .map(|o| {
                    o == "tauri://localhost"
                        || o == "http://tauri.localhost"
                        || o == "https://tauri.localhost"
                })
                .unwrap_or(false);
            if is_local_shell {
                let base = app.state::<ConfigState>().get().base_url;
                let target = format!("{}/app/{safe_hash}", base.trim_end_matches('/'));
                let encoded = serde_json::to_string(&target)
                    .unwrap_or_else(|_| "\"https://shegong.me/app/#/dashboard\"".to_string());
                let _ = win.eval(&format!("try {{ location.replace({encoded}); }} catch (e) {{}}"));
            } else {
                let h_json = serde_json::to_string(&safe_hash).unwrap_or_else(|_| "\"#/dashboard\"".to_string());
                let _ = win.eval(&format!("try {{ location.hash = {h_json}; }} catch (e) {{}}"));
            }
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
    let _guard = match ResetGuard::acquire() {
        Some(guard) => guard,
        None => return Ok(json!({ "ok": true, "busy": true, "message": "正在检查或下载更新中" })),
    };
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
                tel.enqueue("info", "updater", format!("开始下载新版本: v{new_ver}"), json!({ "version": new_ver }));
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
    let open_dash = MenuItem::with_id(app, "open_dash", "打开工作台", true, None::<&str>)?;
    let toggle_pet = MenuItem::with_id(app, "toggle_pet", "显示 / 隐藏桌宠", true, None::<&str>)?;
    let open_cfg = MenuItem::with_id(app, "open_cfg", "设置", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open_dash, &toggle_pet, &open_cfg, &quit])?;

    let tray_icon = tauri::include_image!("icons/tray-icon.png");
    TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("社工工作台")
        .icon(tray_icon)
        .on_menu_event(|app, ev| match ev.id.as_ref() {
            "open_dash" => show_main_and_hash(app, Some("#/dashboard")),
            "toggle_pet" => {
                let app_c = app.clone();
                tauri::async_runtime::spawn(async move {
                    let cfg_state = app_c.state::<ConfigState>();
                    let next = cfg_state
                        .update(|c| c.show_pet = !c.show_pet)
                        .map(|c| c.show_pet)
                        .unwrap_or(false);
                    if next {
                        let _ = ensure_pet_window(&app_c);
                    } else if let Some(win) = app_c.get_webview_window("pet") {
                        let _ = win.hide();
                    }
                });
            }
            "open_cfg" => {
                let app_c = app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = open_settings_window(&app_c);
                });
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
