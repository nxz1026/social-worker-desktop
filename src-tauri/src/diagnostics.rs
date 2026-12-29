use chrono::Local;
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

const MAX_LOG_LINES: usize = 200;

pub struct LogBuffer {
    lines: Mutex<VecDeque<String>>,
}

impl LogBuffer {
    pub fn new() -> Self {
        Self {
            lines: Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES)),
        }
    }

    pub fn push(&self, msg: impl AsRef<str>) {
        let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
        let sanitized = sanitize(msg.as_ref());
        let line = format!("[{ts}] {sanitized}");
        let mut guard = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_LOG_LINES {
            guard.pop_front();
        }
        guard.push_back(line);
    }

    pub fn dump(&self) -> String {
        self.lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn sanitize(raw: &str) -> String {
    // 防御性脱敏：绝不在诊断日志中留存 token / password / secret / authorization
    let low = raw.to_ascii_lowercase();
    if low.contains("x-token")
        || low.contains("password")
        || low.contains("bearer ")
        || low.contains("sk-sw-")
        || low.contains("authorization")
        || low.contains("secret")
    {
        return "[已脱敏记录]".to_string();
    }
    raw.chars().take(300).collect()
}

pub fn export_diagnostics_file(
    app: &AppHandle,
    base_url: &str,
    watch_count: usize,
    logs: &LogBuffer,
) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_local_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("social-worker"))
        .join("logs");
    fs::create_dir_all(&dir).map_err(|e| format!("创建日志目录失败: {e}"))?;
    let name = format!("sw-diagnostics-{}.txt", Local::now().format("%Y%m%d-%H%M%S"));
    let path = dir.join(name);
    let content = format!(
        "社工工作台桌面客户端诊断日志\n\
         版本: {}\n\
         系统: {} ({})\n\
         服务端地址: {}\n\
         当前监听文件数: {}\n\
         导出时间: {}\n\
         ---\n{}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        base_url,
        watch_count,
        Local::now().to_rfc3339(),
        logs.dump()
    );
    fs::write(&path, content).map_err(|e| format!("写入诊断日志失败: {e}"))?;
    Ok(path)
}
