(function () {
  'use strict';

  var video = document.getElementById('pet-video');
  var stage = document.getElementById('stage');
  var menu = document.getElementById('menu');
  var bubble = document.getElementById('bubble');

  var CLIPS = {
    idle: { src: 'pet/idle.webm', loop: true },
    thinking: { src: 'pet/thinking.webm', loop: true },
    celebrate: { src: 'pet/celebrate.webm', loop: false },
    rescue: { src: 'pet/rescue.webm', loop: false },
    scold: { src: 'pet/scold.webm', loop: false },
  };

  var currentState = 'idle';
  var bubbleTimer = null;
  var resetTimer = null;

  function invoke(cmd, args) {
    if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) {
      return window.__TAURI__.core.invoke(cmd, args || {});
    }
    return Promise.resolve();
  }

  function showBubble(text, ms) {
    if (!text) return;
    bubble.textContent = text;
    bubble.classList.add('show');
    if (bubbleTimer) clearTimeout(bubbleTimer);
    bubbleTimer = setTimeout(function () {
      bubble.classList.remove('show');
    }, ms || 2600);
  }

  function playState(state, message) {
    var key = CLIPS[state] ? state : 'idle';
    var cfg = CLIPS[key];
    if (resetTimer) {
      clearTimeout(resetTimer);
      resetTimer = null;
    }
    currentState = key;
    video.loop = cfg.loop;
    var nextSrc = cfg.src;
    if (video.getAttribute('src') !== nextSrc) {
      video.setAttribute('src', nextSrc);
      video.load();
    } else {
      try { video.currentTime = 0; } catch (e) {}
    }
    var p = video.play();
    if (p && typeof p.catch === 'function') p.catch(function () {});
    if (message) showBubble(message, cfg.loop ? 3400 : 3000);

    // Non-looping clips automatically return to idle after finishing
    if (!cfg.loop) {
      resetTimer = setTimeout(function () {
        if (currentState === key) playState('idle');
      }, 4500);
    }
  }

  video.addEventListener('ended', function () {
    if (!video.loop && currentState !== 'idle') {
      playState('idle');
    }
  });

  // Drag window with left button
  var dragStart = null;
  stage.addEventListener('mousedown', function (ev) {
    if (ev.button !== 0) return;
    menu.classList.remove('open');
    dragStart = { x: ev.screenX, y: ev.screenY };
  });
  stage.addEventListener('mousemove', function (ev) {
    if (!dragStart) return;
    var dx = Math.abs(ev.screenX - dragStart.x);
    var dy = Math.abs(ev.screenY - dragStart.y);
    if (dx > 3 || dy > 3) {
      dragStart = null;
      invoke('sw_pet_start_drag').catch(function () {});
    }
  });
  window.addEventListener('mouseup', function () {
    dragStart = null;
  });

  var btnCare = document.getElementById('btn-care');
  var CARE_KEY = 'sw_pet_care_on';
  var careTimer = null;
  var careEnabled = false;
  try { careEnabled = localStorage.getItem(CARE_KEY) === '1'; } catch (e) {}

  function updateCareUi() {
    if (btnCare) btnCare.textContent = '喝水护眼提醒：' + (careEnabled ? '开' : '关');
    if (careTimer) { clearInterval(careTimer); careTimer = null; }
    if (careEnabled) {
      careTimer = setInterval(function () {
        showBubble('忙了快一小时啦，喝口水歇歇眼睛吧 ☕', 4800);
      }, 50 * 60 * 1000);
    }
  }
  updateCareUi();

  // Single click -> lightweight status tip; double click -> open workbench
  var clickTimer = null;
  stage.addEventListener('click', function () {
    if (menu.classList.contains('open')) {
      menu.classList.remove('open');
      return;
    }
    if (clickTimer) {
      clearTimeout(clickTimer);
      clickTimer = null;
      invoke('sw_pet_open_main', { hash: '#/dashboard' }).catch(function () {});
      return;
    }
    clickTimer = setTimeout(function () {
      clickTimer = null;
      showBubble('双子星陪你干活中 · 拖文件给我或右键菜单 ✨', 2600);
    }, 230);
  });

  function closeMenu() {
    menu.classList.remove('open');
  }

  // Right click -> functional context menu
  stage.addEventListener('contextmenu', function (ev) {
    ev.preventDefault();
    var willOpen = !menu.classList.contains('open');
    menu.classList.toggle('open', willOpen);
    if (willOpen) {
      try { window.focus(); } catch (e) {}
    }
  });

  // Auto-close menu on blur, hide, Escape, or outside click
  window.addEventListener('blur', closeMenu);
  document.addEventListener('visibilitychange', function () {
    if (document.hidden) closeMenu();
  });
  window.addEventListener('keydown', function (ev) {
    if (ev.key === 'Escape') closeMenu();
  });
  document.addEventListener('click', function (ev) {
    if (!menu.classList.contains('open')) return;
    if (!menu.contains(ev.target) && !stage.contains(ev.target)) closeMenu();
  });

  menu.addEventListener('click', function (ev) {
    var btn = ev.target && ev.target.closest ? ev.target.closest('button') : null;
    if (!btn) return;
    var act = btn.getAttribute('data-act');
    menu.classList.remove('open');
    if (act === 'open-main') {
      invoke('sw_pet_open_main', { hash: '#/dashboard' }).catch(function () {});
    } else if (act === 'open-copilot') {
      invoke('sw_pet_open_main', { hash: '#/copilot' }).catch(function () {});
    } else if (act === 'open-people') {
      invoke('sw_pet_open_main', { hash: '#/people' }).catch(function () {});
    } else if (act === 'toggle-care') {
      careEnabled = !careEnabled;
      try { localStorage.setItem(CARE_KEY, careEnabled ? '1' : '0'); } catch (e) {}
      updateCareUi();
      showBubble(careEnabled ? '好哒，每 50 分钟提醒你喝口水 ☕' : '已关闭喝水护眼提醒', 2800);
    } else if (act === 'open-settings') {
      invoke('sw_open_settings').catch(function () {
        showBubble('打开设置失败', 2200);
      });
    } else if (act === 'check-update') {
      showBubble('正在检查更新…', 4000);
      invoke('sw_check_update')
        .then(function (res) {
          if (res && res.hasUpdate) {
            showBubble('发现新版本 v' + String(res.version || ''), 3500);
          } else {
            showBubble('已是最新版本', 2600);
          }
        })
        .catch(function () {
          showBubble('检查更新失败', 2600);
        });
    } else if (act === 'hide') {
      invoke('sw_pet_set_visible', { visible: false }).catch(function () {});
    } else if (act === 'quit') {
      invoke('sw_pet_quit').catch(function (err) {
        console.error('sw_pet_quit failed:', err);
        showBubble('退出失败，请从右下角托盘退出', 2800);
      });
    }
  });

  // Listen to task-driven state events emitted from Rust / main workbench
  function bindEvents() {
    if (window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen) {
      window.__TAURI__.event.listen('sw-host:pet-state', function (ev) {
        var payload = (ev && ev.payload) || {};
        playState(String(payload.state || 'idle'), payload.message ? String(payload.message) : '');
      });
      window.__TAURI__.event.listen('sw-host:pet-blur', closeMenu);
      return true;
    }
    return false;
  }
  if (!bindEvents()) {
    var tries = 0;
    var timer = setInterval(function () {
      tries += 1;
      if (bindEvents() || tries >= 20) clearInterval(timer);
    }, 250);
  }
})();