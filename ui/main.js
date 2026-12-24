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

      try {
        var probe = await invoke('sw_probe_server');
        if (!probe || !probe.ok) {
          throw new Error((probe && probe.message) || '暂时连不上服务器，请检查网络或确认服务器地址是否正确。');
        }
        var targetBase = String(probe.baseUrl || base).replace(/\/+$/, '');
        hintEl.textContent = '服务端地址：' + targetBase;
        statusEl.textContent = '连接成功，正在打开工作台…';
        location.replace(targetBase + '/app/#/dashboard');
      } catch (err) {
        loadingBar.classList.add('hidden');
        errorActions.classList.remove('hidden');
        statusEl.textContent = (err && err.message) || '暂时连不上服务器，请检查网络或确认服务器地址是否正确。';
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
        statusEl.textContent = '导出失败：' + (err.message || err);
      }
    };

    connect();
  }

  // ---------- 设置页 ----------
  async function initSettingsPage() {
    var form = document.getElementById('settingsForm');
    if (!form) return;
    var baseInput = document.getElementById('baseUrl');
    var scInput = document.getElementById('floatingShortcut');
    var autoSyncSilentInput = document.getElementById('autoSyncSilent');
    var autoSyncInput = document.getElementById('autoSyncPrompt');
    var msgBox = document.getElementById('msgBox');
    var btnExport = document.getElementById('btnExportLogs');
    var btnBack = document.getElementById('btnBackHome');

    try {
      var cfg = await invoke('sw_get_server_config');
      baseInput.value = cfg.baseUrl || 'https://shegong.me';
      scInput.value = cfg.floatingShortcut || 'Alt+Space';
      if (autoSyncSilentInput) autoSyncSilentInput.checked = cfg.autoSyncSilent !== false;
      autoSyncInput.checked = cfg.autoSyncPrompt !== false;
    } catch (e) {
      showMsg(msgBox, '读取配置失败：' + (e.message || e), 'err');
    }

    // 支持直接按下组合键录入快捷键
    scInput.addEventListener('keydown', function (e) {
      if (['Control', 'Alt', 'Shift', 'Meta'].indexOf(e.key) !== -1) return;
      if (!e.ctrlKey && !e.altKey && !e.metaKey) return;
      e.preventDefault();
      var parts = [];
      if (e.ctrlKey) parts.push('Ctrl');
      if (e.altKey) parts.push('Alt');
      if (e.shiftKey) parts.push('Shift');
      if (e.metaKey) parts.push('Super');
      var k = e.key === ' ' ? 'Space' : (e.key.length === 1 ? e.key.toUpperCase() : e.key);
      parts.push(k);
      scInput.value = parts.join('+');
    });

    form.addEventListener('submit', async function (e) {
      e.preventDefault();
      try {
        var r = await invoke('sw_set_server_config', {
          baseUrl: baseInput.value.trim(),
          floatingShortcut: scInput.value.trim(),
          autoSyncPrompt: !!autoSyncInput.checked,
          autoSyncSilent: autoSyncSilentInput ? !!autoSyncSilentInput.checked : true,
        });
        showMsg(msgBox, '已保存设置（服务器：' + r.baseUrl + '，快捷键：' + r.floatingShortcut + '）', 'ok');
      } catch (err) {
        showMsg(msgBox, '保存失败：' + (err.message || err), 'err');
      }
    });

    if (btnExport) btnExport.onclick = async function () {
      try {
        var r = await invoke('sw_export_diagnostics');
        showMsg(msgBox, '诊断日志已导出：' + (r.localLogPath || ''), 'ok');
      } catch (err) {
        showMsg(msgBox, '导出失败：' + (err.message || err), 'err');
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
