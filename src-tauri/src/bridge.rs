use crate::config::origin_of;

/// 生成注入到主窗口的 `window.SW_HOST` 统一宿主桥接脚本（与鸿蒙 ArkWeb 共享同一契约）。
pub fn build_init_script(base_url: &str, version: &str) -> String {
    let allowed_origin = origin_of(base_url).unwrap_or_else(|| "https://shegong.me".to_string());
    let origin_json = serde_json::to_string(&allowed_origin).unwrap_or_else(|_| "\"https://shegong.me\"".to_string());
    let ver_json = serde_json::to_string(version).unwrap_or_else(|_| "\"0.1.0\"".to_string());
    format!(
        r#"(function () {{
  'use strict';
  var ALLOWED_ORIGIN = {origin_json};
  var HOST_VERSION = {ver_json};
  var curOrigin = '';
  try {{ curOrigin = location.origin || ''; }} catch (e) {{}}
  var isLocalShell = curOrigin === 'tauri://localhost' || curOrigin === 'http://tauri.localhost' || curOrigin === 'https://tauri.localhost';
  if (!isLocalShell && curOrigin !== ALLOWED_ORIGIN) return;

  function invoke(cmd, args) {{
    var p = null;
    if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) {{
      p = window.__TAURI__.core.invoke(cmd, args || {{}});
    }} else if (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) {{
      p = window.__TAURI_INTERNALS__.invoke(cmd, args || {{}});
    }} else {{
      return Promise.reject(new Error('桌面宿主接口未就绪'));
    }}
    return Promise.resolve(p).catch(function (e) {{
      if (e instanceof Error) throw e;
      var msg = typeof e === 'string' ? e : '';
      if (!msg) {{
        try {{ msg = JSON.stringify(e); }} catch (_err) {{ msg = String(e || '未知错误'); }}
      }}
      throw new Error(msg || '未知错误');
    }});
  }}

  function readToken() {{
    try {{ return localStorage.getItem('sw_token') || ''; }} catch (e) {{ return ''; }}
  }}

  window.SW_HOST = {{
    platform: 'windows',
    version: HOST_VERSION,
    openFile: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_open_file', {{
        url: String(o.url || ''),
        filename: String(o.filename || ''),
        project: String(o.project || ''),
        activity: String(o.activity || ''),
        relPath: String(o.relPath || ''),
        watchForSync: o.watchForSync !== false,
        token: readToken()
      }});
    }},
    syncModifiedFile: function (watchId) {{
      return invoke('sw_sync_modified_file', {{
        watchId: String(watchId || ''),
        token: readToken()
      }});
    }},
    notify: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_notify', {{
        title: String(o.title || '社工工作台'),
        body: String(o.body || ''),
        route: String(o.route || '')
      }});
    }},
    pickFiles: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_pick_files', {{
        mode: String(o.mode || 'files'),
        accept: Array.isArray(o.accept) ? o.accept : []
      }});
    }},
    getServerConfig: function () {{
      return invoke('sw_get_server_config');
    }},
    setServerConfig: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_set_server_config', {{
        baseUrl: o.baseUrl !== undefined ? String(o.baseUrl) : null,
        floatingShortcut: o.floatingShortcut !== undefined ? String(o.floatingShortcut) : null,
        autoSyncPrompt: o.autoSyncPrompt !== undefined ? Boolean(o.autoSyncPrompt) : null
      }});
    }},
    uploadDiagnostics: function () {{
      return invoke('sw_export_diagnostics');
    }}
  }};

  // 将 Rust 文件修改事件转发为 Web 标准 CustomEvent
  function bindEvents() {{
    if (window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen) {{
      window.__TAURI__.event.listen('sw-host:file-modified', function (ev) {{
        window.dispatchEvent(new CustomEvent('sw-host:file-modified', {{ detail: ev.payload || {{}} }}));
      }});
      return true;
    }}
    return false;
  }}
  if (!bindEvents()) {{
    var tries = 0;
    var timer = setInterval(function () {{
      tries += 1;
      if (bindEvents() || tries >= 20) clearInterval(timer);
    }}, 250);
  }}
}})();"#,
        origin_json = origin_json,
        ver_json = ver_json,
    )
}
