use crate::config::origin_of;

/// 生成注入到主窗口的 `window.SW_HOST` 统一宿主桥接脚本（与鸿蒙 ArkWeb 共享同一契约）。
pub fn build_init_script(base_url: &str, version: &str) -> String {
    let allowed_origin = origin_of(base_url).unwrap_or_else(|| "https://shegong.me".to_string());
    let origin_json = serde_json::to_string(&allowed_origin).unwrap_or_else(|_| "\"https://shegong.me\"".to_string());
    let ver_json = serde_json::to_string(version).unwrap_or_else(|_| "\"0.2.0\"".to_string());
    format!(
        r#"(function () {{
  'use strict';
  var ALLOWED_ORIGIN = {origin_json};
  var HOST_VERSION = {ver_json};
  var curOrigin = '';
  try {{ curOrigin = location.origin || ''; }} catch (e) {{}}
  var isLocalShell = curOrigin === 'tauri://localhost' || curOrigin === 'http://tauri.localhost' || curOrigin === 'https://tauri.localhost';
  if (!isLocalShell && curOrigin !== ALLOWED_ORIGIN) return;

  try {{ document.documentElement.dataset.swHost = 'windows'; }} catch (e) {{}}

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

  var lastSyncedToken = null;
  var syncingToken = false;
  function syncTokenToHost() {{
    var tok = readToken();
    if (syncingToken || tok === lastSyncedToken) return;
    syncingToken = true;
    invoke('sw_register_session', {{ token: tok }}).then(function () {{
      lastSyncedToken = tok;
      syncingToken = false;
    }}, function () {{
      syncingToken = false;
    }});
  }}
  syncTokenToHost();
  setInterval(syncTokenToHost, 10000);

  // 自动捕获 WebView JS 异常上报至服务端，方便远程排障
  var errReportTimes = [];
  var errDedup = {{}};
  function reportJsError(category, msg, detail) {{
    var now = Date.now();
    var key = category + '|' + String(msg || '');
    if (errDedup[key] && now - errDedup[key] < 60000) return;
    errReportTimes = errReportTimes.filter(function (t) {{ return now - t < 30000; }});
    if (errReportTimes.length >= 5) return;
    errDedup[key] = now;
    errReportTimes.push(now);
    invoke('sw_client_log', {{
      level: 'error',
      category: category,
      message: String(msg || 'unknown js error'),
      detail: detail || {{}}
    }}).catch(function () {{}});
  }}
  window.addEventListener('error', function (ev) {{
    reportJsError('js_error', ev.message || 'Script error', {{
      filename: ev.filename || '',
      lineno: ev.lineno || 0,
      colno: ev.colno || 0
    }});
  }});
  window.addEventListener('unhandledrejection', function (ev) {{
    var r = ev.reason;
    var msg = (r && r.message) ? r.message : String(r || 'Unhandled rejection');
    reportJsError('js_promise', msg, {{}});
  }});

  window.SW_HOST = {{
    platform: 'windows',
    version: HOST_VERSION,
    openDeliverable: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_open_deliverable', {{
        unitId: String(o.unitId || ''),
        projectId: String(o.projectId || ''),
        deliverableKey: String(o.deliverableKey || ''),
        assetId: String(o.assetId || ''),
        downloadUrl: String(o.downloadUrl || ''),
        syncUrl: String(o.syncUrl || ''),
        filename: String(o.filename || 'document.docx'),
        expectedSha256: String(o.expectedSha256 || ''),
        localProjectDir: String(o.localProjectDir || ''),
        activitySubdir: String(o.activitySubdir || ''),
        token: readToken()
      }});
    }},
    uploadToInbox: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_upload_to_inbox', {{
        projectId: String(o.projectId || ''),
        unitId: String(o.unitId || ''),
        localPaths: Array.isArray(o.localPaths) ? o.localPaths : [],
        inboxUrl: o.inboxUrl ? String(o.inboxUrl) : null,
        autoApply: o.autoApply !== undefined ? Boolean(o.autoApply) : null,
        token: readToken()
      }});
    }},
    exportUnitToLocalDir: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_export_unit_to_local_dir', {{
        unitId: String(o.unitId || ''),
        zipUrl: o.zipUrl ? String(o.zipUrl) : null,
        destDir: String(o.destDir || 'desktop'),
        token: readToken(),
        force: Boolean(o.force)
      }});
    }},
    openPrintPdf: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_open_print_pdf', {{
        url: String(o.url || ''),
        filename: String(o.filename || 'print.pdf'),
        token: readToken()
      }});
    }},
    getActiveEdits: function () {{
      return invoke('sw_get_active_edits');
    }},
    peekPendingFiles: function () {{
      return invoke('sw_peek_pending_files');
    }},
    clearPendingFiles: function () {{
      return invoke('sw_clear_pending_files');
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
        autoSyncPrompt: o.autoSyncPrompt !== undefined ? Boolean(o.autoSyncPrompt) : null,
        autoSyncSilent: o.autoSyncSilent !== undefined ? Boolean(o.autoSyncSilent) : null
      }});
    }},
    uploadDiagnostics: function () {{
      return invoke('sw_export_diagnostics');
    }},
    checkUpdate: function () {{
      return invoke('sw_check_update');
    }},
    setPetState: function (state, message) {{
      return invoke('sw_pet_set_state', {{
        state: String(state || 'idle'),
        message: message ? String(message) : ''
      }});
    }},
    setPetVisible: function (visible) {{
      return invoke('sw_pet_set_visible', {{
        visible: Boolean(visible)
      }});
    }},
    capabilities: ['local_fs', 'wps_sync', 'feishu_events', 'v7_deliverables'],
    listLocalDir: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_list_local_dir', {{
        dirPath: String(o.dirPath || ''),
        force: Boolean(o.force)
      }});
    }},
    saveFileToLocal: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_save_file_to_local', {{
        downloadUrl: String(o.downloadUrl || ''),
        destDir: String(o.destDir || 'desktop'),
        filename: String(o.filename || 'file'),
        token: readToken(),
        force: Boolean(o.force)
      }});
    }},
    authorizeLocalDir: function (dirPath) {{
      return invoke('sw_authorize_local_dir', {{
        dirPath: String(dirPath || '')
      }});
    }},
    revealInExplorer: function (opts) {{
      var o = opts || {{}};
      return invoke('sw_reveal_in_explorer', {{
        path: String(o.path || ''),
        openFile: Boolean(o.openFile)
      }});
    }}
  }};

  function bindEvents() {{
    if (window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen) {{
      var evNames = [
        'sw-host:file-modified',
        'sw-host:file-auto-synced',
        'sw-host:deliverable-conflict',
        'sw-host:edit-state',
        'sw-host:external-files',
        'sw-host:desktop-event'
      ];
      evNames.forEach(function (name) {{
        window.__TAURI__.event.listen(name, function (ev) {{
          window.dispatchEvent(new CustomEvent(name, {{ detail: ev.payload || {{}} }}));
        }}).catch(function () {{}});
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
