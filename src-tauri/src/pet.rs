use crate::config::ConfigState;
use crate::tray::show_main_and_hash;
use crate::{verify_caller_origin, OkResult};
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager, State, Webview, WebviewUrl, WebviewWindowBuilder};

pub fn emit_pet_state(app: &AppHandle, state: &str, message: &str) {
    let valid = matches!(state, "idle" | "thinking" | "celebrate" | "rescue" | "scold");
    let st = if valid { state } else { "idle" };
    let _ = app.emit_to("pet", "sw-host:pet-state", json!({ "state": st, "message": message }));
}

pub fn ensure_pet_window(app: &AppHandle) -> tauri::Result<()> {
    if let Some(win) = app.get_webview_window("pet") {
        let _ = win.show();
        return Ok(());
    }
    let mut builder = WebviewWindowBuilder::new(app, "pet", WebviewUrl::App("pet.html".into()))
        .title("社工桌宠")
        .inner_size(168.0, 162.0)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .shadow(false);

    if let Ok(Some(mon)) = app.primary_monitor() {
        let size = mon.size();
        let scale = mon.scale_factor();
        let lw = size.width as f64 / scale;
        let lh = size.height as f64 / scale;
        let x = (lw - 192.0).max(20.0);
        let y = (lh - 192.0).max(20.0);
        builder = builder.position(x, y);
    }
    let _ = builder.build()?;
    Ok(())
}

#[tauri::command]
pub fn sw_pet_start_drag(window: tauri::Window) -> Result<(), String> {
    if window.label() != "pet" {
        return Err("仅桌宠窗口支持拖拽".to_string());
    }
    window.start_dragging().map_err(|e| format!("启动拖拽失败: {e}"))
}

#[tauri::command]
pub fn sw_pet_open_main(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    hash: Option<String>,
) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    show_main_and_hash(&app, hash.as_deref().or(Some("#/dashboard")));
    Ok(OkResult { ok: true })
}

#[tauri::command]
pub fn sw_pet_set_state(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    state: String,
    message: Option<String>,
) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    emit_pet_state(&app, &state, message.as_deref().unwrap_or(""));
    Ok(OkResult { ok: true })
}

#[tauri::command]
pub async fn sw_pet_set_visible(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
    visible: bool,
) -> Result<OkResult, String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    let _ = cfg_state.update(|c| c.show_pet = visible);
    if visible {
        let _ = ensure_pet_window(&app);
        if let Some(win) = app.get_webview_window("pet") {
            let _ = win.show();
        }
    } else if let Some(win) = app.get_webview_window("pet") {
        let _ = win.hide();
    }
    Ok(OkResult { ok: true })
}

#[tauri::command]
pub fn sw_pet_quit(
    app: AppHandle,
    webview: Webview,
    cfg_state: State<'_, ConfigState>,
) -> Result<(), String> {
    verify_caller_origin(&webview, &cfg_state.get().base_url)?;
    if webview.label() != "pet" {
        return Err("仅桌宠窗口允许调用退出指令".to_string());
    }
    app.exit(0);
    Ok(())
}
