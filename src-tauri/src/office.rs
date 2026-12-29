use crate::config::ConfigState;
use crate::diagnostics::LogBuffer;
use crate::telemetry::TelemetryState;
use crate::HttpClientState;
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
    pub sync_url: String,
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

pub struct OfficeWatchRegistry {
    entries: Arc<Mutex<HashMap<String, WatchEntry>>>,
    watchers: Mutex<HashMap<String, RecommendedWatcher>>,
    upload_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// 仅检测当前目标文件自身对应的 Office/LibreOffice 锁文件，避免共享目录下其他文档误报锁定。
pub fn is_file_locked(path: &Path) -> bool {
    let Some(parent) = path.parent() else { return false };
    let Some(fname) = path.file_name().and_then(|s| s.to_str()) else { return false };
    let fname_low = fname.to_ascii_lowercase();
    let tail_low = if fname.chars().count() > 2 {
        fname.chars().skip(2).collect::<String>().to_ascii_lowercase()
    } else {
        String::new()
    };
    let word_exact = format!("~${fname_low}");
    let word_short = if !tail_low.is_empty() {
        format!("~${tail_low}")
    } else {
        String::new()
    };
    let lo_lock = format!(".~lock.{fname_low}#");
    let Ok(rd) = fs::read_dir(parent) else { return false };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name == word_exact || (!word_short.is_empty() && name == word_short) || name == lo_lock {
            return true;
        }
    }
    false
}

fn event_hits_target(ev_path: &Path, target_file: &Path) -> bool {
    if ev_path == target_file {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        if let (Some(a), Some(b)) = (ev_path.file_name(), target_file.file_name()) {
            return a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy());
        }
    }
    false
}

pub fn cleanup_stale_workspace(app: &AppHandle) {
    let ws = app
        .path()
        .app_local_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("social-worker"))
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
        let mut locks = self.upload_locks.lock().unwrap_or_else(|e| e.into_inner());
        locks
            .entry(watch_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn count(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn remove(&self, watch_id: &str) {
        self.watchers.lock().unwrap_or_else(|e| e.into_inner()).remove(watch_id);
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).remove(watch_id);
        self.upload_locks.lock().unwrap_or_else(|e| e.into_inner()).remove(watch_id);
    }

    pub fn active_edits(&self) -> Vec<ActiveEdit> {
        let snapshot: Vec<(ActiveEdit, PathBuf)> = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|e| {
                (
                    ActiveEdit {
                        watch_id: e.watch_id.clone(),
                        project: e.project.clone(),
                        activity: e.activity.clone(),
                        rel_path: e.rel_path.clone(),
                        filename: e.filename.clone(),
                        locked: false,
                    },
                    e.local_path.clone(),
                )
            })
            .collect();
        snapshot
            .into_iter()
            .map(|(mut item, path)| {
                item.locked = is_file_locked(&path);
                item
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

        // 在锁外构建并启动 watcher，避免 watch() 失败留下孤儿 entry
        let entries_ref = Arc::clone(&self.entries);
        let wid = watch_id.clone();
        let upload_lock = self.upload_lock_for(&watch_id);
        let last_emit: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let last_emit_ref = Arc::clone(&last_emit);

        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            let Ok(ev) = res else { return };
            let hits_target = ev.paths.iter().any(|p| event_hits_target(p, &target_file));
            if !hits_target {
                return;
            }
            {
                let mut ts = last_emit_ref.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(prev) = *ts {
                    if prev.elapsed() < Duration::from_millis(1200) {
                        return;
                    }
                }
                *ts = Some(Instant::now());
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
                    let guard = entries_c.lock().unwrap_or_else(|e| e.into_inner());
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

                // 仅当开启静默自动同步且持有有效会话 token 时自动回传
                if cfg.auto_sync_silent && !tok.is_empty() {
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
                                let mut guard = entries_c.lock().unwrap_or_else(|e| e.into_inner());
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
                            crate::emit_pet_state(&app_c, "celebrate", "WPS 刚帮你存好新版本 ✨");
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
                            crate::emit_pet_state(&app_c, "rescue", "检测到冲突，已帮你保护原文件");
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

        // 锁外筛选可淘汰候选，避免持锁进行磁盘 read_dir
        let candidates: Vec<(String, Instant, PathBuf)> = {
            let es = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if es.len() >= MAX_WATCHERS {
                es.values()
                    .filter(|e| e.watch_id != watch_id)
                    .map(|e| (e.watch_id.clone(), e.registered_at, e.local_path.clone()))
                    .collect()
            } else {
                Vec::new()
            }
        };
        let mut unlocked_oldest: Vec<(String, Instant)> = candidates
            .into_iter()
            .filter(|(_, _, p)| !is_file_locked(p))
            .map(|(id, ts, _)| (id, ts))
            .collect();
        unlocked_oldest.sort_by_key(|(_, ts)| *ts);

        let mut evicted_ids = Vec::new();
        {
            let mut ws = self.watchers.lock().unwrap_or_else(|e| e.into_inner());
            ws.remove(&watch_id);
            let mut es = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            for (evict_id, _) in unlocked_oldest {
                if ws.len() < MAX_WATCHERS {
                    break;
                }
                es.remove(&evict_id);
                ws.remove(&evict_id);
                evicted_ids.push(evict_id);
            }
            es.insert(watch_id.clone(), entry);
            ws.insert(watch_id, watcher);
        }
        if !evicted_ids.is_empty() {
            let mut locks = self.upload_locks.lock().unwrap_or_else(|e| e.into_inner());
            for id in evicted_ids {
                locks.remove(&id);
            }
        }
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
    let upload_url = if entry.sync_url.starts_with("http://") || entry.sync_url.starts_with("https://") {
        entry.sync_url.clone()
    } else {
        format!("{}/{}", base_url.trim_end_matches('/'), entry.sync_url.trim_start_matches('/'))
    };
    let part = Part::bytes(bytes.to_vec()).file_name(sanitize_filename(&entry.filename));
    let mut form = Form::new();
    if !entry.base_sha256.is_empty() {
        form = form.text("expected_sha256", entry.base_sha256.clone());
    }
    form = form.part("file", part);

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

fn is_windows_reserved_name(stem: &str) -> bool {
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn sanitize_filename(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    if base.is_empty() || base == "." || base == ".." {
        return "document.docx".to_string();
    }
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '&' | '%' | '^' | '!' | '(' | ')' => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return "document.docx".to_string();
    }
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    if is_windows_reserved_name(stem) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

pub fn sanitize_subdir(sub: &str) -> Option<String> {
    let t = sub.trim();
    if t.is_empty() || t == "." || t == ".." || t.contains("..") {
        return None;
    }
    let base = t.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if base.is_empty() || base == "." || base == ".." {
        return None;
    }
    let safe = sanitize_filename(base);
    if safe == "document.docx" && base != "document.docx" {
        None
    } else {
        Some(safe)
    }
}

pub fn workspace_file_path(app: &AppHandle, project: &str, activity: &str, rel_path: &str, filename: &str) -> PathBuf {
    let key = format!("{project}|{activity}|{rel_path}|{filename}");
    let short_hash = &sha256_hex(key.as_bytes())[..12];
    let dir = app
        .path()
        .app_local_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("social-worker"))
        .join("workspace")
        .join(short_hash);
    let _ = fs::create_dir_all(&dir);
    dir.join(sanitize_filename(filename))
}
