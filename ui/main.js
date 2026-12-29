(function () {
  'use strict';

  function invoke(cmd, args) {
    if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) {
      return window.__TAURI__.core.invoke(cmd, args || {});
    }
    if (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) {
      return window.__TAURI_INTERNALS__.invoke(cmd, args || {});
    }
    return Promise.reject(new Error('桌面宿主接口未就绪'));
  }

  function errMsg(err, fallback) {
    return typeof err === 'string' ? err : (err && err.message) || fallback;
  }

  function showMsg(el, text, kind) {
    if (!el) return;
    el.textContent = text;
    el.className = 'msg ' + (kind || 'ok');
  }

  // ---------- 启动探测页 ----------
  async function initStartupPage() {
    var statusEl = document.getElementById('statusText');
    var hintEl = document.getElementById('serverHint');
    var loadingBar = document.getElementById('loadingBar');
    var errorActions = document.getElementById('errorActions');
    var btnRetry = document.getElementById('btnRetry');
    var btnSettings = document.getElementById('btnSettings');
    var btnDiag = document.getElementById('btnDiag');
    if (!statusEl) return;

    async function connect() {
      loadingBar.classList.remove('hidden');
      errorActions.classList.add('hidden');
      statusEl.textContent = '正在连接服务端…';

      var cfg = { baseUrl: 'https://shegong.me' };
      try {
        cfg = await invoke('sw_get_server_config');
      } catch (e) {
        statusEl.textContent = '读取本地配置失败，将尝试默认地址';
      }
      var base = String(cfg.baseUrl || 'https://shegong.me').replace(/\/+$/, '');
      hintEl.textContent = '服务端地址：' + base;

      var startedAt = Date.now();
      try {
        var probe = await invoke('sw_probe_server');
        if (!probe || !probe.ok) {
          throw new Error((probe && probe.message) || '暂时连不上服务器，请检查网络或确认服务器地址是否正确。');
        }
        var targetBase = String(probe.baseUrl || base).replace(/\/+$/, '');
        hintEl.textContent = '服务端地址：' + targetBase;
        statusEl.textContent = '连接成功，正在打开工作台…';
        var waitMs = Math.max(0, 1200 - (Date.now() - startedAt));
        if (waitMs > 0) {
          await new Promise(function (resolve) { setTimeout(resolve, waitMs); });
        }
        location.replace(targetBase + '/app/#/dashboard');
      } catch (err) {
        loadingBar.classList.add('hidden');
        errorActions.classList.remove('hidden');
        statusEl.textContent = errMsg(err, '暂时连不上服务器，请检查网络或确认服务器地址是否正确。');
      }
    }

    if (btnRetry) btnRetry.onclick = connect;
    if (btnSettings) btnSettings.onclick = function () {
      invoke('sw_open_settings').catch(function () {
        location.href = 'settings.html';
      });
    };
    if (btnDiag) btnDiag.onclick = async function () {
      try {
        var r = await invoke('sw_export_diagnostics');
        statusEl.textContent = r && r.localLogPath
          ? '诊断日志已导出：' + r.localLogPath
          : '诊断日志已导出';
      } catch (err) {
        statusEl.textContent = '导出失败：' + errMsg(err, '未知错误');
      }
    };

    connect();
  }

  // ---------- 设置页 ----------
  async function initSettingsPage() {
    var form = document.getElementById('settingsForm');
    if (!form) return;
    var baseInput = document.getElementById('baseUrl');
    var autoSyncSilentInput = document.getElementById('autoSyncSilent');
    var autoSyncInput = document.getElementById('autoSyncPrompt');
    var msgBox = document.getElementById('msgBox');
    var btnExport = document.getElementById('btnExportLogs');
    var btnDevtools = document.getElementById('btnOpenDevtools');
    var btnBack = document.getElementById('btnBackHome');

    try {
      var cfg = await invoke('sw_get_server_config');
      baseInput.value = cfg.baseUrl || 'https://shegong.me';
      if (autoSyncSilentInput) autoSyncSilentInput.checked = cfg.autoSyncSilent !== false;
      autoSyncInput.checked = cfg.autoSyncPrompt !== false;
    } catch (e) {
      showMsg(msgBox, '读取配置失败：' + errMsg(e, '未知错误'), 'err');
    }

    form.addEventListener('submit', async function (e) {
      e.preventDefault();
      try {
        var r = await invoke('sw_set_server_config', {
          baseUrl: baseInput.value.trim(),
          autoSyncPrompt: !!autoSyncInput.checked,
          autoSyncSilent: autoSyncSilentInput ? !!autoSyncSilentInput.checked : true,
        });
        showMsg(msgBox, '已保存设置（服务器：' + r.baseUrl + '）', 'ok');
      } catch (err) {
        showMsg(msgBox, '保存失败：' + errMsg(err, '未知错误'), 'err');
      }
    });

    if (btnExport) btnExport.onclick = async function () {
      try {
        var r = await invoke('sw_export_diagnostics');
        showMsg(msgBox, '诊断日志已导出：' + (r.localLogPath || ''), 'ok');
      } catch (err) {
        showMsg(msgBox, '导出失败：' + errMsg(err, '未知错误'), 'err');
      }
    };

    if (btnDevtools) btnDevtools.onclick = async function () {
      try {
        await invoke('sw_open_devtools');
      } catch (err) {
        showMsg(msgBox, '打开调试工具失败：' + errMsg(err, '未知错误'), 'err');
      }
    };

    if (btnBack) btnBack.onclick = async function () {
      try {
        await invoke('sw_navigate_main', { hash: '#/dashboard' });
      } catch (_err) {
        location.href = 'index.html';
      }
    };
  }

  initStartupPage();
  initSettingsPage();
})();
