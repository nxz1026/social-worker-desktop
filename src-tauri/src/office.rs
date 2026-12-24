use crate::diagnostics::LogBuffer;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Clone)]
pub struct WatchEntry {
    pub watch_id: String,
    pub local_path: PathBuf,
    pub filename: String,
    pub project: String,
    pub activity: String,
    pub rel_path: String,
    pub last_sha256: String,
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

pub struct OfficeWatchRegistry {
    entries: Arc<Mutex<HashMap<String, WatchEntry>>>,
    watchers: Mutex<HashMap<String, RecommendedWatcher>>,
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
                if ts.elapsed() < Duration::from_millis(1500) {
                    return;
                }
                *ts = Instant::now();
            }

            let Ok(bytes) = fs::read(&target_file) else {
                return;
            };
            let new_sha = sha256_hex(&bytes);
            let payload = {
                let mut guard = entries_ref.lock().unwrap();
                let Some(cur) = guard.get_mut(&wid) else {
                    return;
                };
                if cur.last_sha256 == new_sha {
                    return;
                }
                cur.last_sha256 = new_sha;
                FileModifiedPayload {
                    watch_id: cur.watch_id.clone(),
                    filename: cur.filename.clone(),
                    project: cur.project.clone(),
                    activity: cur.activity.clone(),
                    rel_path: cur.rel_path.clone(),
                    local_path: cur.local_path.to_string_lossy().to_string(),
                }
            };
            logs.push(format!("检测到本地文档修改: {}", payload.filename));
            let _ = app.emit_to("main", "sw-host:file-modified", payload);
        })
        .map_err(|e| format!("启动文件监听失败: {e}"))?;

        watcher
            .watch(&watch_dir, RecursiveMode::NonRecursive)
            .map_err(|e| format!("监听目录失败: {e}"))?;

        self.watchers.lock().unwrap().insert(watch_id, watcher);
        Ok(())
    }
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
