use crate::config::ConfigState;
use crate::diagnostics::LogBuffer;
use crate::telemetry::TelemetryState;
use crate::{encode_path_segment, HttpClientState};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use reqwest::multipart::{Form, Part};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

const MAX_WATCHERS: usize = 30;
const NOTIFY_COOLDOWN: Duration = Duration::from_secs(300);
const CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

#[derive(Clone)]
pub struct WatchEntry {
    pub watch_id: String,
    pub local_path: PathBuf,
    pub filename: String,
    pub project: String,
    pub activity: String,
    pub rel_path: String,
    pub last_sha256: String,
    pub base_sha256: String,
    pub last_notify_at: Option<Instant>,
    pub registered_at: Instant,
    pub sync_url: Option<String>,
    pub kind: String, // "file" | "deliverable" | "satisfaction" | "people"
}

#[derive(Debug, Clone)]
pub struct SyncUploadErr {
    pub is_conflict: bool,
    pub message: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeliverableConflictPayload {
    watch_id: String,
    filename: String,
    project: String,
    activity: String,
    rel_path: String,
    message: String,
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
    backup_reused: bool,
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
    upload_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

pub fn is_file_locked(path: &Path) -> bool {
    let Some(parent) = path.parent() else { return false };
    let Ok(rd) = fs::read_dir(parent) else { return false };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("~$") || name.starts_with(".~lock.") {
            return true;
        }
    }
    false
}

pub fn cleanup_stale_workspace(app: &AppHandle) {
    let ws = app
        .path()
        .app_local_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("workspace");
    let Ok(rd) = fs::read_dir(&ws) else { return };
    let now = SystemTime::now();
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let locked = fs::read_dir(&dir)
            .ok()
            .map(|sub| {
                sub.flatten().any(|f| {
                    let n = f.file_name().to_string_lossy().to_string();
                    n.starts_with("~$") || n.starts_with(".~lock.")
                })
            })
            .unwrap_or(false);
        if locked {
            continue;
        }
        let latest_mtime = fs::read_dir(&dir)
            .ok()
            .and_then(|sub| {
                sub.flatten()
                    .filter_map(|f| f.metadata().ok()?.modified().ok())
                    .max()
            })
            .or_else(|| entry.metadata().ok()?.modified().ok());
        if let Some(mt) = latest_mtime {
            if now.duration_since(mt).unwrap_or_default() > CACHE_TTL {
                let _ = fs::remove_dir_all(&dir);
            }
        }
    }
}

impl OfficeWatchRegistry {
    pub fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            watchers: Mutex::new(HashMap::new()),
            upload_locks: Mutex::new(HashMap::new()),
        }
    }

    pub fn upload_lock_for(&self, watch_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.upload_locks.lock().unwrap();
        locks
            .entry(watch_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn count(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    pub fn get(&self, watch_id: &str) -> Option<WatchEntry> {
        self.entries.lock().unwrap().get(watch_id).cloned()
    }

    pub fn update_hash(&self, watch_id: &str, sha256: String) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(watch_id) {
            entry.last_sha256 = sha256.clone();
            entry.base_sha256 = sha256;
        }
    }

    pub fn active_edits(&self) -> Vec<ActiveEdit> {
        let guard = self.entries.lock().unwrap();
        guard
            .values()
            .filter(|e| e.kind == "file" || e.kind == "deliverable")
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

        // 先清理旧同 id watcher，并在超限时淘汰最老未锁定项
        {
            let mut ws = self.watchers.lock().unwrap();
            ws.remove(&watch_id);
            let mut es = self.entries.lock().unwrap();
            while ws.len() >= MAX_WATCHERS {
                let oldest = es
                    .values()
                    .filter(|e| !is_file_locked(&e.local_path) && e.watch_id != watch_id)
                    .min_by_key(|e| e.registered_at)
                    .map(|e| e.watch_id.clone());
                let Some(evict_id) = oldest else { break };
                es.remove(&evict_id);
                ws.remove(&evict_id);
            }
            es.insert(watch_id.clone(), entry.clone());
        }

        let entries_ref = Arc::clone(&self.entries);
        let wid = watch_id.clone();
        let upload_lock = self.upload_lock_for(&watch_id);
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
            let lock_c = Arc::clone(&upload_lock);

            tauri::async_runtime::spawn(async move {
                // 等待 WPS/Office 写入稳定（避开中间截断状态）
                tokio::time::sleep(Duration::from_millis(1600)).await;
                // 按 watch_id 串行化上传，避免连续 Ctrl+S 触发并发假 409 自冲突
                let _upload_guard = lock_c.lock().await;
                let Ok(bytes) = fs::read(&target_c) else { return };
                if bytes.is_empty() {
                    return;
                }
                let new_sha = sha256_hex(&bytes);
                let cur = {
                    let guard = entries_c.lock().unwrap();
                    let Some(c) = guard.get(&wid_c) else { return };
                    if c.last_sha256 == new_sha {
                        return;
                    }
                    c.clone()
                };

                logs_c.push(format!("检测到本地文档修改: {}", cur.filename));
                let cfg = app_c.state::<ConfigState>().get();
                let tel = app_c.state::<Arc<TelemetryState>>().inner().clone();
                let tok = tel.token();

                // 若开启静默自动回传且持有有效会话 token，直接自动同步回工作台（带 expected_sha256 防冲突）
                if (cfg.auto_sync_silent || cur.sync_url.is_some()) && !tok.is_empty() {
                    let http = app_c.state::<HttpClientState>().0.clone();
                    let res = upload_entry_bytes(&http, &cfg.base_url, &cur, &bytes, &tok).await;
                    match res {
                        Ok(val) => {
                            let server_sha = val
                                .pointer("/asset/sha256")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| new_sha.clone());
                            let should_notify = {
                                let mut guard = entries_c.lock().unwrap();
                                if let Some(slot) = guard.get_mut(&wid_c) {
                                    slot.last_sha256 = new_sha.clone();
                                    slot.base_sha256 = server_sha;
                                    let fire = slot
                                        .last_notify_at
                                        .map(|t| t.elapsed() >= NOTIFY_COOLDOWN)
                                        .unwrap_or(true);
                                    if fire {
                                        slot.last_notify_at = Some(Instant::now());
                                    }
                                    fire
                                } else {
                                    true
                                }
                            };
                            if cur.kind == "deliverable" {
                                tel.enqueue("info", "office", format!("交付物已自动同步回工作台: {}", cur.filename), json!({ "deliverable_key": cur.rel_path }));
                                if should_notify {
                                    let _ = app_c
                                        .notification()
                                        .builder()
                                        .title("交付物已自动同步回工作台")
                                        .body(format!("《{}》（已启用 WPS 精修保护锁）", cur.filename))
                                        .show();
                                }
                                let _ = app_c.emit_to("main", "sw-host:file-auto-synced", AutoSyncedPayload {
                                    watch_id: cur.watch_id.clone(),
                                    filename: cur.filename.clone(),
                                    project: cur.project.clone(),
                                    activity: cur.activity.clone(),
                                    rel_path: cur.rel_path.clone(),
                                    backup_path: None,
                                    backup_reused: false,
                                });
                            } else if cur.sync_url.is_some() {
                                let msg = if cur.kind == "people" {
                                    let linked = val.get("linked").and_then(|v| v.as_i64()).unwrap_or(0);
                                    let created = val.get("created").and_then(|v| v.as_i64()).unwrap_or(0);
                                    format!("名单已自动回传：关联 {linked} 人，新建 {created} 人")
                                } else {
                                    let cnt = val.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
                                    format!("满意度评分已自动回传：共 {cnt} 条")
                                };
                                tel.enqueue("info", "excel_sync", msg.clone(), json!({ "filename": cur.filename }));
                                if should_notify {
                                    let _ = app_c.notification().builder().title("表格已自动同步").body(&msg).show();
                                }
                                let _ = app_c.emit_to("main", "sw-host:excel-synced", ExcelSyncedPayload {
                                    filename: cur.filename.clone(),
                                    project: cur.project.clone(),
                                    activity: cur.activity.clone(),
                                    kind: cur.kind.clone(),
                                    message: msg,
                                });
                            } else {
                                let backup_path = val.get("backup_path").and_then(|v| v.as_str()).map(|s| s.to_string());
                                let backup_reused = val.get("backup_reused").and_then(|v| v.as_bool()).unwrap_or(false);
                                tel.enqueue("info", "office", format!("自动静默同步完成: {}", cur.filename), json!({ "backup_reused": backup_reused }));
                                if should_notify {
                                    let hint = if backup_reused { "沿用本轮编辑前快照" } else { "旧版已备份" };
                                    let _ = app_c
                                        .notification()
                                        .builder()
                                        .title("文档已自动同步回工作台")
                                        .body(format!("《{}》（{hint}）", cur.filename))
                                        .show();
                                }
                                let _ = app_c.emit_to("main", "sw-host:file-auto-synced", AutoSyncedPayload {
                                    watch_id: cur.watch_id.clone(),
                                    filename: cur.filename.clone(),
                                    project: cur.project.clone(),
                                    activity: cur.activity.clone(),
                                    rel_path: cur.rel_path.clone(),
                                    backup_path,
                                    backup_reused,
                                });
                            }
                            return;
                        }
                        Err(err) if err.is_conflict => {
                            tel.enqueue("warn", "office", format!("检测到远端版本冲突，已中止回传: {}", err.message), json!({ "filename": cur.filename }));
                            let _ = app_c
                                .notification()
                                .builder()
                                .title("文档存在远端版本冲突（已暂停回传）")
                                .body(format!("《{}》：{}", cur.filename, err.message))
                                .show();
                            let _ = app_c.emit_to("main", "sw-host:deliverable-conflict", DeliverableConflictPayload {
                                watch_id: cur.watch_id.clone(),
                                filename: cur.filename.clone(),
                                project: cur.project.clone(),
                                activity: cur.activity.clone(),
                                rel_path: cur.rel_path.clone(),
                                message: err.message,
                            });
                            return;
                        }
                        Err(err) => {
                            tel.enqueue("warn", "office", format!("自动同步失败，降级为手动提示: {}", err.message), json!({ "filename": cur.filename }));
                            let _ = app_c
                                .notification()
                                .builder()
                                .title("文档自动同步已暂停")
                                .body(format!("《{}》：{}", cur.filename, err.message))
                                .show();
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

pub async fn upload_entry_bytes(
    client: &reqwest::Client,
    base_url: &str,
    entry: &WatchEntry,
    bytes: &[u8],
    token: &str,
) -> Result<Value, SyncUploadErr> {
    let (upload_url, form) = if let Some(ref custom_url) = entry.sync_url {
        let full = if custom_url.starts_with("http://") || custom_url.starts_with("https://") {
            custom_url.clone()
        } else {
            format!("{}/{}", base_url.trim_end_matches('/'), custom_url.trim_start_matches('/'))
        };
        let part = Part::bytes(bytes.to_vec()).file_name(sanitize_filename(&entry.filename));
        let mut f = Form::new();
        if entry.kind == "deliverable" && !entry.base_sha256.is_empty() {
            f = f.text("expected_sha256", entry.base_sha256.clone());
        }
        (full, f.part("file", part))
    } else {
        let (sub, upload_name) = split_sub_and_name(&entry.rel_path, &entry.filename);
        let full = format!(
            "{}/sw-api/api/projects/{}/activities/{}/upload",
            base_url.trim_end_matches('/'),
            encode_path_segment(&entry.project),
            encode_path_segment(&entry.activity),
        );
        let part = Part::bytes(bytes.to_vec()).file_name(upload_name);
        let mut f = Form::new()
            .text("sub", sub)
            .text("overwrite", "true");
        if !entry.base_sha256.is_empty() {
            f = f.text("expected_sha256", entry.base_sha256.clone());
        }
        (full, f.part("file", part))
    };

    if let Err(msg) = crate::config::verify_url_origin(&upload_url, base_url) {
        return Err(SyncUploadErr {
            is_conflict: false,
            message: msg,
        });
    }
    let resp = client
        .post(&upload_url)
        .header("x-token", token.trim())
        .timeout(Duration::from_secs(120))
        .multipart(form)
        .send()
        .await
        .map_err(|e| SyncUploadErr {
            is_conflict: false,
            message: format!("请求失败: {e}"),
        })?;
    let status = resp.status();
    let code = status.as_u16();
    let val: Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(SyncUploadErr {
            is_conflict: crate::archive::is_sha256_conflict(code, &val),
            message: crate::archive::extract_error_message(code, &val),
        });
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
