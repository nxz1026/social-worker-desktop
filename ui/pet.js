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
    if (message) showBubble(message, cfg.loop ? 3200 : 2800);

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

  // Single click -> celebrate; double click -> open workbench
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
      playState('celebrate', '加油～');
    }, 230);
  });

  // Right click -> lightweight context menu
  stage.addEventListener('contextmenu', function (ev) {
    ev.preventDefault();
    menu.classList.toggle('open');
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
    } else if (act === 'hide') {
      invoke('sw_pet_set_visible', { visible: false }).catch(function () {});
    } else if (act && CLIPS[act]) {
      var labels = {
        thinking: '正在努力思考中…',
        celebrate: '太棒啦！',
        rescue: '别慌，我来救场！',
        scold: '注意检查红灯哦～',
      };
      playState(act, labels[act] || '');
    }
  });

  // Listen to state events emitted from Rust / main workbench
  function bindEvents() {
    if (window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen) {
      window.__TAURI__.event.listen('sw-host:pet-state', function (ev) {
        var payload = (ev && ev.payload) || {};
        playState(String(payload.state || 'idle'), payload.message ? String(payload.message) : '');
      });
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
