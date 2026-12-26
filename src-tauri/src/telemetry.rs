use crate::config::ConfigState;
use crate::diagnostics::LogBuffer;
use crate::HttpClientState;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::Notify;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteLogEntry {
    pub level: String,
    pub category: String,
    pub message: String,
    pub detail: Value,
    pub ts: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DesktopEventItem {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    route: String,
}

#[derive(Debug, Deserialize)]
struct EventsPollResp {
    #[serde(default)]
    events: Vec<DesktopEventItem>,
}

pub struct TelemetryState {
    auth_token: Mutex<String>,
    pending: Mutex<Vec<RemoteLogEntry>>,
    flush_notify: Arc<Notify>,
    local_logs: Arc<LogBuffer>,
    last_event_route: Mutex<Option<String>>,
}

impl TelemetryState {
    pub fn new(local_logs: Arc<LogBuffer>) -> Self {
        Self {
            auth_token: Mutex::new(String::new()),
            pending: Mutex::new(Vec::new()),
            flush_notify: Arc::new(Notify::new()),
            local_logs,
            last_event_route: Mutex::new(None),
        }
    }

    pub fn set_last_event_route(&self, route: String) {
        if !route.trim().is_empty() {
            *self.last_event_route.lock().unwrap_or_else(|e| e.into_inner()) = Some(route.trim().to_string());
        }
    }

    pub fn last_event_route(&self) -> Option<String> {
        self.last_event_route.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 仅保存在内存中供后台上报/事件轮询使用，严禁写入磁盘或日志。
    pub fn set_token(&self, token: String) {
        let mut guard = self.auth_token.lock().unwrap_or_else(|e| e.into_inner());
        let clean = token.trim().to_string();
        let became_ready = guard.is_empty() && !clean.is_empty();
        *guard = clean;
        if became_ready {
            self.flush_notify.notify_one();
        }
    }

    pub fn token(&self) -> String {
        self.auth_token.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn enqueue(
        &self,
        level: &str,
        category: &str,
        message: impl Into<String>,
        detail: Value,
    ) {
        let msg = sanitize_str(&message.into());
        let lvl = level.to_ascii_lowercase();
        self.local_logs.push(format!("[{lvl}/{category}] {msg}"));

        let entry = RemoteLogEntry {
            level: lvl.clone(),
            category: category.to_string(),
            message: msg,
            detail: sanitize_detail(detail),
            ts: Utc::now().to_rfc3339(),
        };
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(entry);
        if guard.len() > 200 {
            let overflow = guard.len() - 200;
            guard.drain(0..overflow);
        }
        drop(guard);

        if matches!(lvl.as_str(), "error" | "warn" | "warning") {
            self.flush_notify.notify_one();
        }
    }

    fn drain_batch(&self, max_items: usize) -> Vec<RemoteLogEntry> {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let n = guard.len().min(max_items);
        guard.drain(0..n).collect()
    }

    fn requeue_front(&self, mut items: Vec<RemoteLogEntry>) {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        items.append(&mut *guard);
        if items.len() > 200 {
            let overflow = items.len() - 200;
            items.drain(0..overflow);
        }
        *guard = items;
    }

    pub fn trigger_flush(&self) {
        self.flush_notify.notify_one();
    }
}

fn sanitize_str(raw: &str) -> String {
    let low = raw.to_ascii_lowercase();
    if low.contains("x-token") || low.contains("password") || low.contains("bearer ") || low.contains("sk-sw-") {
        return "[已脱敏]".to_string();
    }
    raw.chars().take(600).collect()
}

fn sanitize_detail(val: Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map.into_iter().take(20) {
                let kl = k.to_ascii_lowercase();
                if kl.contains("token") || kl.contains("password") || kl.contains("secret") || kl.contains("auth") {
                    out.insert(k, json!("[REDACTED]"));
                } else {
                    out.insert(k, v);
                }
            }
            Value::Object(out)
        }
        _ => json!({}),
    }
}

fn os_info_str() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

pub fn spawn_telemetry_loops(app: AppHandle) {
    let app_for_logs = app.clone();
    tauri::async_runtime::spawn(async move {
        let client = app_for_logs.state::<HttpClientState>().0.clone();

        loop {
            let tel = app_for_logs.state::<Arc<TelemetryState>>().inner().clone();
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(15)) => {}
                _ = tel.flush_notify.notified() => {}
            }
            let cfg = app_for_logs.state::<ConfigState>().get();
            if !cfg.auto_upload_logs {
                continue;
            }
            let tok = tel.token();
            if tok.is_empty() {
                continue;
            }
            let batch = tel.drain_batch(50);
            if batch.is_empty() {
                continue;
            }
            let url = format!("{}/sw-api/api/client/logs", cfg.base_url.trim_end_matches('/'));
            let payload = json!({
                "client_id": cfg.client_id,
                "app_version": env!("CARGO_PKG_VERSION"),
                "os_info": os_info_str(),
                "entries": batch,
            });
            let ok = client
                .post(&url)
                .header("x-token", &tok)
                .json(&payload)
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false);
            if !ok {
                tel.requeue_front(batch);
            }
        }
    });

    let app_for_ev = app;
    tauri::async_runtime::spawn(async move {
        let client = app_for_ev.state::<HttpClientState>().0.clone();

        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            let cfg = app_for_ev.state::<ConfigState>().get();
            let tel = app_for_ev.state::<Arc<TelemetryState>>().inner().clone();
            let tok = tel.token();
            if tok.is_empty() {
                continue;
            }
            let ev_url = format!(
                "{}/sw-api/api/client/events/poll?limit=10",
                cfg.base_url.trim_end_matches('/'),
            );
            if let Ok(ev_resp) = client.get(&ev_url).header("x-token", &tok).send().await {
                if ev_resp.status().is_success() {
                    if let Ok(parsed) = ev_resp.json::<EventsPollResp>().await {
                        for ev in parsed.events {
                            if !ev.route.is_empty() {
                                tel.set_last_event_route(ev.route.clone());
                            }
                            let _ = app_for_ev
                                .notification()
                                .builder()
                                .title(&ev.title)
                                .body(&ev.body)
                                .show();
                            let _ = app_for_ev.emit_to("main", "sw-host:desktop-event", &ev);
                            let pet_msg = if ev.title.trim().is_empty() {
                                "收到新提醒".to_string()
                            } else {
                                ev.title.trim().chars().take(16).collect()
                            };
                            crate::emit_pet_state(&app_for_ev, "celebrate", &pet_msg);
                        }
                    }
                }
            }
        }
    });
}
