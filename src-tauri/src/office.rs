use crate::config::ConfigState;
use crate::diagnostics::LogBuffer;
use crate::telemetry::TelemetryState;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use reqwest::multipart::{Form, Part};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

#[derive(Clone)]
pub struct WatchEntry {
    pub watch_id: String,
    pub local_path: PathBuf,
    pub filename: String,
    pub project: String,
    pub activity: String,
    pub rel_path: String,
    pub last_sha256: String,
    pub sync_url: Option<String>,
    pub kind: String, // "file" | "satisfaction" | "people"
}

#[derive(Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActiveEdit {
    pub watch_id: String,
    pub project: String,
    pub activity: String,
    pub rel_path: String,
    pub filename: String,
    pub locked: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileModifiedPayload {
    watch_id: String,
    filename: String,
    project: String,
    activity: String,
    rel_path: String,
    local_path: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AutoSyncedPayload {
    watch_id: String,
    filename: String,
    project: String,
    activity: String,
    rel_path: String,
    backup_path: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExcelSyncedPayload {
    filename: String,
    project: String,
    activity: String,
    kind: String,
    message: String,
}

pub struct OfficeWatchRegistry {
    entries: Arc<Mutex<HashMap<String, WatchEntry>>>,
    watchers: Mutex<HashMap<String, RecommendedWatcher>>,
}

pub fn is_file_locked(path: &Path) -> bool {
    let Some(parent) = path.parent() else { return false };
    let Some(fname) = path.file_name().and_then(|s| s.to_str()) else { return false };
    let Ok(rd) = fs::read_dir(parent) else { return false };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("~$") && fname.contains(name.trim_start_matches("~$")) {
            return true;
        }
        if name.starts_with(".~lock.") && name.contains(fname) {
            return true;
        }
    }
    false
}

impl OfficeWatchRegistry {
    pub fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            watchers: Mutex::new(HashMap::new()),
        }
    }

    pub fn count(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    pub fn get(&self, watch_id: &str) -> Option<WatchEntry> {
        self.entries.lock().unwrap().get(watch_id).cloned()
    }

    pub fn update_hash(&self, watch_id: &str, sha256: String) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(watch_id) {
            entry.last_sha256 = sha256;
        }
    }

    pub fn active_edits(&self) -> Vec<ActiveEdit> {
        let guard = self.entries.lock().unwrap();
        guard
            .values()
            .filter(|e| e.kind == "file")
            .map(|e| ActiveEdit {
                watch_id: e.watch_id.clone(),
                project: e.project.clone(),
                activity: e.activity.clone(),
                rel_path: e.rel_path.clone(),
                filename: e.filename.clone(),
                locked: is_file_locked(&e.local_path),
            })
            .collect()
    }

    pub fn register(
        &self,
        app: AppHandle,
        entry: WatchEntry,
        logs: Arc<LogBuffer>,
    ) -> Result<(), String> {
        let watch_id = entry.watch_id.clone();
        let watch_dir = entry
            .local_path
            .parent()
            .ok_or_else(|| "无法确定本地缓存目录".to_string())?
            .to_path_buf();
        let target_file = entry.local_path.clone();

        self.entries
            .lock()
            .unwrap()
            .insert(watch_id.clone(), entry.clone());

        let entries_ref = Arc::clone(&self.entries);
        let wid = watch_id.clone();
        let last_emit = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(10)));
        let last_emit_ref = Arc::clone(&last_emit);

        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            let Ok(ev) = res else { return };
            let hits_target = ev.paths.iter().any(|p| p == &target_file);
            if !hits_target {
                return;
            }
            {
                let mut ts = last_emit_ref.lock().unwrap();
                if ts.elapsed() < Duration::from_millis(1200) {
                    return;
                }
                *ts = Instant::now();
            }

            let app_c = app.clone();
            let entries_c = Arc::clone(&entries_ref);
            let wid_c = wid.clone();
            let logs_c = Arc::clone(&logs);
            let target_c = target_file.clone();

            tauri::async_runtime::spawn(async move {
                // 等待 WPS/Office 写入稳定（避开中间截断状态）
                tokio::time::sleep(Duration::from_millis(1600)).await;
                let Ok(bytes) = fs::read(&target_c) else { return };
                if bytes.is_empty() {
                    return;
                }
                let new_sha = sha256_hex(&bytes);
                let cur = {
                    let mut guard = entries_c.lock().unwrap();
                    let Some(c) = guard.get_mut(&wid_c) else { return };
                    if c.last_sha256 == new_sha {
                        return;
                    }
                    c.last_sha256 = new_sha.clone();
                    c.clone()
                };

                logs_c.push(format!("检测到本地文档修改: {}", cur.filename));
                let cfg = app_c.state::<ConfigState>().get();
                let tel = app_c.state::<Arc<TelemetryState>>().inner().clone();
                let tok = tel.token();

                // 若开启静默自动回传且持有有效会话 token，直接自动同步回工作台
                if (cfg.auto_sync_silent || cur.sync_url.is_some()) && !tok.is_empty() {
                    let res = upload_entry_bytes(&cfg.base_url, &cur, &bytes, &tok).await;
                    match res {
                        Ok(val) => {
                            if cur.sync_url.is_some() {
                                let msg = if cur.kind == "people" {
                                    let linked = val.get("linked").and_then(|v| v.as_i64()).unwrap_or(0);
                                    let created = val.get("created").and_then(|v| v.as_i64()).unwrap_or(0);
                                    format!("名单已自动回传：关联 {linked} 人，新建 {created} 人")
                                } else {
                                    let cnt = val.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
                                    format!("满意度评分已自动回传：共 {cnt} 条")
                                };
                                tel.enqueue("info", "excel_sync", msg.clone(), json!({ "filename": cur.filename }));
                                let _ = app_c.notification().builder().title("表格已自动同步").body(&msg).show();
                                let _ = app_c.emit_to("main", "sw-host:excel-synced", ExcelSyncedPayload {
                                    filename: cur.filename.clone(),
                                    project: cur.project.clone(),
                                    activity: cur.activity.clone(),
                                    kind: cur.kind.clone(),
                                    message: msg,
                                });
                            } else {
                                let backup_path = val.get("backup_path").and_then(|v| v.as_str()).map(|s| s.to_string());
                                tel.enqueue("info", "office", format!("自动静默同步完成: {}", cur.filename), json!({}));
                                let _ = app_c
                                    .notification()
                                    .builder()
                                    .title("文档已自动同步回工作台")
                                    .body(format!("《{}》（旧版已备份）", cur.filename))
                                    .show();
                                let _ = app_c.emit_to("main", "sw-host:file-auto-synced", AutoSyncedPayload {
                                    watch_id: cur.watch_id.clone(),
                                    filename: cur.filename.clone(),
                                    project: cur.project.clone(),
                                    activity: cur.activity.clone(),
                                    rel_path: cur.rel_path.clone(),
                                    backup_path,
                                });
                            }
                            return;
                        }
                        Err(err) => {
                            tel.enqueue("warn", "office", format!("自动同步失败，降级为手动提示: {err}"), json!({ "filename": cur.filename }));
                        }
                    }
                }

                // 降级或关闭静默同步时弹手动横幅
                if cfg.auto_sync_prompt {
                    let _ = app_c.emit_to("main", "sw-host:file-modified", FileModifiedPayload {
                        watch_id: cur.watch_id.clone(),
                        filename: cur.filename.clone(),
                        project: cur.project.clone(),
                        activity: cur.activity.clone(),
                        rel_path: cur.rel_path.clone(),
                        local_path: cur.local_path.to_string_lossy().to_string(),
                    });
                }
            });
        })
        .map_err(|e| format!("启动文件监听失败: {e}"))?;

        watcher
            .watch(&watch_dir, RecursiveMode::NonRecursive)
            .map_err(|e| format!("监听目录失败: {e}"))?;

        self.watchers.lock().unwrap().insert(watch_id, watcher);
        Ok(())
    }
}

pub fn spawn_edit_state_loop(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last: Vec<ActiveEdit> = Vec::new();
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let cur = app.state::<OfficeWatchRegistry>().active_edits();
            if cur != last {
                last = cur.clone();
                let _ = app.emit_to("main", "sw-host:edit-state", json!({ "edits": cur }));
            }
        }
    });
}

async fn upload_entry_bytes(
    base_url: &str,
    entry: &WatchEntry,
    bytes: &[u8],
    token: &str,
) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("初始化上传器失败: {e}"))?;

    let (upload_url, form) = if let Some(ref custom_url) = entry.sync_url {
        let full = if custom_url.starts_with("http://") || custom_url.starts_with("https://") {
            custom_url.clone()
        } else {
            format!("{}/{}", base_url.trim_end_matches('/'), custom_url.trim_start_matches('/'))
        };
        let part = Part::bytes(bytes.to_vec()).file_name(sanitize_filename(&entry.filename));
        (full, Form::new().part("file", part))
    } else {
        let (sub, upload_name) = split_sub_and_name(&entry.rel_path, &entry.filename);
        let proj_enc = url::form_urlencoded::byte_serialize(entry.project.as_bytes()).collect::<String>();
        let act_enc = url::form_urlencoded::byte_serialize(entry.activity.as_bytes()).collect::<String>();
        let full = format!(
            "{}/sw-api/api/projects/{}/activities/{}/upload",
            base_url.trim_end_matches('/'),
            proj_enc.replace('+', "%20"),
            act_enc.replace('+', "%20"),
        );
        let part = Part::bytes(bytes.to_vec()).file_name(upload_name);
        (
            full,
            Form::new().text("sub", sub).text("overwrite", "true").part("file", part),
        )
    };

    let resp = client
        .post(&upload_url)
        .header("x-token", token.trim())
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("请求失败: {e}"))?;
    let status = resp.status();
    let val: Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        let msg = val
            .get("detail")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(msg);
    }
    Ok(val)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("document.docx");
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            _ => c,
        })
        .collect();
    if cleaned.trim().is_empty() {
        "document.docx".to_string()
    } else {
        cleaned
    }
}

pub fn workspace_file_path(app: &AppHandle, project: &str, activity: &str, rel_path: &str, filename: &str) -> PathBuf {
    let key = format!("{project}|{activity}|{rel_path}|{filename}");
    let short_hash = &sha256_hex(key.as_bytes())[..12];
    let dir = app
        .path()
        .app_local_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("workspace")
        .join(short_hash);
    let _ = fs::create_dir_all(&dir);
    dir.join(sanitize_filename(filename))
}

pub fn split_sub_and_name(rel_path: &str, fallback_filename: &str) -> (String, String) {
    let norm = rel_path.replace('\\', "/").trim_start_matches('/').to_string();
    if let Some((parent, name)) = norm.rsplit_once('/') {
        (parent.to_string(), sanitize_filename(name))
    } else if !norm.is_empty() {
        (String::new(), sanitize_filename(&norm))
    } else {
        (String::new(), sanitize_filename(fallback_filename))
    }
}
