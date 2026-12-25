/* 303329.xyz 本地超精细诊断日志（本地持久化，不上传；仅用户在反馈弹窗主动提交时打包上传）
   - 记录 console.* / 未捕获异常 / Promise 拒绝 / 资源加载失败
   - 记录 fetch 请求 URL、脱敏请求体摘要、HTTP 状态、耗时、响应摘要（失败响应记录更多）
   - 记录用户点击、路由跳转、前后台切换、在线状态、登录状态变化
   - 存 localStorage['crs_diag_v1']，跨页面跳转（含跳去登录中转页再回来）仍保留 */
(function () {
  'use strict';
  if (window.__crsDiagInstalled) return;
  window.__crsDiagInstalled = true;

  var IN_IFRAME = (function(){ try { return window.self !== window.top; } catch (e) { return true; } })();
  var LS_KEY = 'crs_diag_v1';
  var MAX_MEM = 12000;      // 内存环形缓冲上限（条）
  var MAX_LS_CHARS = 4200000; // localStorage 安全字符预算（约 4MB）
  var MAX_ARG = 3000;       // 单个字符串字段最大长度
  var seq = 0;
  var t0 = Date.now();
  var buf = [];
  var dirty = false;

  try {
    var old = IN_IFRAME ? [] : JSON.parse(localStorage.getItem(LS_KEY) || '[]');
    if (Array.isArray(old)) {
      buf = old.filter(function (x) { return x && x.t; }).slice(-6000);
      for (var i = 0; i < buf.length; i++) if (buf[i].s > seq) seq = buf[i].s;
    }
  } catch (e) {}

  function safeStr(v, depth) {
    depth = depth || 0;
    try {
      if (v == null) return String(v);
      if (typeof v === 'string') return v.length > MAX_ARG ? v.slice(0, MAX_ARG) + '…(' + v.length + '字)' : v;
      if (v instanceof Error) return (v.name || 'Error') + ': ' + v.message + (v.stack ? '\n' + String(v.stack).slice(0, 1800) : '');
      if (typeof v === 'number' || typeof v === 'boolean') return String(v);
      if (typeof v === 'function') return '[Function ' + (v.name || '') + ']';
      if (depth >= 3) return '[Object]';
      if (Array.isArray(v)) return '[' + v.slice(0, 20).map(function (x) { return safeStr(x, depth + 1); }).join(',') + (v.length > 20 ? '…共' + v.length + '项' : '') + ']';
      var keys = Object.keys(v).slice(0, 30);
      var parts = keys.map(function (k) {
        return k + ':' + safeStr(v[k], depth + 1);
      });
      var out = '{' + parts.join(',') + '}';
      return out.length > MAX_ARG ? out.slice(0, MAX_ARG) + '…' : out;
    } catch (e) { return '[Unserializable]'; }
  }

  /* 敏感字段脱敏：保留长度与业务语义，不泄露完整凭据 */
  var SENSITIVE_KEYS = /^(password|pass|token|access_token|refresh_token|sessiontoken|session_token|wb_token|authorization|apikey|secret|phonecode|code|sms_code)$/i;
  function redactObj(obj) {
    if (!obj || typeof obj !== 'object') return obj;
    if (Array.isArray(obj)) return obj.slice(0, 50).map(redactObj);
    var out = {};
    for (var k in obj) {
      if (!Object.prototype.hasOwnProperty.call(obj, k)) continue;
      if (SENSITIVE_KEYS.test(k)) {
        var val = obj[k];
        out[k] = val ? '<已脱敏 len=' + String(val).length + '>' : val;
      } else if (k === 'logs' && Array.isArray(obj[k])) {
        out[k] = '<日志数组 ' + obj[k].length + ' 条>';
      } else if (typeof obj[k] === 'object' && obj[k] !== null) {
        out[k] = redactObj(obj[k]);
      } else {
        out[k] = obj[k];
      }
    }
    return out;
  }

  function cleanUrl(u) {
    try {
      var url = new URL(u, location.origin);
      ['wb_code', 'token', 'code', 'ticket', 'sharecode'].forEach(function (k) {
        if (url.searchParams.has(k)) {
          var v = url.searchParams.get(k) || '';
          url.searchParams.set(k, 'len:' + v.length + '_' + v.slice(0, 4));
        }
      });
      return url.pathname + url.search + url.hash;
    } catch (e) { return String(u || '').slice(0, 200); }
  }

  function push(type, tag, data) {
    try {
      seq += 1;
      var entry = {
        s: seq,
        ms: Date.now() - t0,
        t: new Date().toISOString(),
        ty: type,
        tag: String(tag || '').slice(0, 80),
        d: typeof data === 'string' ? data.slice(0, MAX_ARG * 2) : data
      };
      buf.push(entry);
      if (buf.length > MAX_MEM) buf.splice(0, buf.length - MAX_MEM);
      dirty = true;
      if (type === 'error') flushNow(); // 错误立即落盘防刷新丢失
    } catch (e) {}
  }

  function flushNow() {
    if (IN_IFRAME) { dirty = false; return; }
    if (!dirty) return;
    dirty = false;
    try {
      var str = JSON.stringify(buf);
      if (str.length > MAX_LS_CHARS) {
        // 超预算时保留后半部分最新日志（优先保留 error/warn）
        var keep = buf.filter(function (x) { return x.ty === 'error' || x.ty === 'warn'; }).slice(-2000);
        var recent = buf.slice(-5000);
        var seen = {};
        var merged = [];
        recent.concat(keep).forEach(function (x) { if (!seen[x.s]) { seen[x.s] = true; merged.push(x); } });
        merged.sort(function (a, b) { return a.s - b.s; });
        while (JSON.stringify(merged).length > MAX_LS_CHARS && merged.length > 500) merged.splice(0, Math.floor(merged.length * 0.2));
        buf = merged;
        str = JSON.stringify(buf);
      }
      localStorage.setItem(LS_KEY, str);
    } catch (e) {
      try {
        buf = buf.slice(-1500);
        localStorage.setItem(LS_KEY, JSON.stringify(buf));
      } catch (e2) {}
    }
  }

  setInterval(flushNow, 1500);
  window.addEventListener('beforeunload', flushNow);
  document.addEventListener('visibilitychange', function () { if (document.hidden) flushNow(); });

  /* 1) 包装 console */
  ['log', 'info', 'warn', 'error', 'debug'].forEach(function (level) {
    var orig = console[level];
    if (typeof orig !== 'function') return;
    console[level] = function () {
      try {
        var args = Array.prototype.slice.call(arguments);
        push(level === 'log' || level === 'info' || level === 'debug' ? 'console' : level, 'console.' + level, args.map(function (a) { return safeStr(a, 0); }).join(' ').slice(0, 5000));
      } catch (e) {}
      return orig.apply(console, arguments);
    };
  });

  /* 2) 全局错误与资源加载失败（capture 阶段才能抓到 script/img/link 加载失败） */
  window.addEventListener('error', function (e) {
    try {
      if (e.target && e.target !== window && (e.target.src || e.target.href)) {
        push('error', 'resource_fail', { src: e.target.src || e.target.href, tag: e.target.tagName });
      } else {
        push('error', 'window_error', { msg: e.message, file: cleanUrl(e.filename || ''), line: e.lineno, col: e.colno, stack: e.error && e.error.stack ? String(e.error.stack).slice(0, 2500) : '' });
      }
    } catch (err) {}
  }, true);
  window.addEventListener('unhandledrejection', function (e) {
    push('error', 'unhandled_rejection', { reason: safeStr(e.reason) });
  });

  /* 3) 包装 fetch：记录业务 API 调用的完整请求/响应上下文 */
  if (window.fetch) {
    var origFetch = window.fetch.bind(window);
    window.fetch = function (input, init) {
      init = init || {};
      var url = typeof input === 'string' ? input : (input && input.url) || '';
      var method = String(init.method || (input && input.method) || 'GET').toUpperCase();
      var isStatic = /\.(js|css|png|jpg|jpeg|gif|webp|svg|woff2?|ico)(\?|$)/i.test(url) || /fonts\.googleapis|cdn\.jsdelivr.*wb-auth/.test(url);
      var reqBody = null;
      try {
        if (init.body && typeof init.body === 'string') {
          try { reqBody = redactObj(JSON.parse(init.body)); }
          catch (_) { reqBody = String(init.body).slice(0, 800); }
        }
      } catch (e) {}
      var start = performance.now ? performance.now() : Date.now();
      var p = origFetch(input, init);
      if (isStatic) return p;
      return p.then(function (resp) {
        var cost = Math.round((performance.now ? performance.now() : Date.now()) - start);
        try {
          var clone = resp.clone();
          clone.text().then(function (txt) {
            var info = { url: cleanUrl(url), method: method, status: resp.status, ok: resp.ok, costMs: cost };
            if (reqBody !== null) info.req = reqBody;
            var limit = resp.ok ? 2500 : 12000;
            info.res = String(txt || '').slice(0, limit) + ((txt && txt.length > limit) ? '…(' + txt.length + '字)' : '');
            push(resp.ok ? 'net' : 'warn', 'fetch', info);
          }).catch(function () {
            push('net', 'fetch', { url: cleanUrl(url), method: method, status: resp.status, costMs: cost, note: 'response body unreadable' });
          });
        } catch (e) {}
        return resp;
      }, function (err) {
        var cost = Math.round((performance.now ? performance.now() : Date.now()) - start);
        push('error', 'fetch_exception', { url: cleanUrl(url), method: method, costMs: cost, error: safeStr(err), req: reqBody });
        throw err;
      });
    };
  }

  /* 4) 交互与生命周期 */
  document.addEventListener('click', function (e) {
    try {
      var el = e.target;
      for (var i = 0; i < 4 && el; i++) {
        if (el.id || /BUTTON|A|INPUT/.test(el.tagName)) break;
        el = el.parentElement;
      }
      if (!el) return;
      var txt = String(el.innerText || el.value || el.placeholder || '').trim().replace(/\s+/g, ' ').slice(0, 50);
      push('ui', 'click', { tag: el.tagName, id: el.id || '', text: txt, href: el.getAttribute && el.getAttribute('href') || '' });
    } catch (err) {}
  }, true);

  ['pushState', 'replaceState'].forEach(function (fn) {
    var orig = history[fn];
    if (typeof orig !== 'function') return;
    history[fn] = function () {
      var ret = orig.apply(history, arguments);
      try { push('nav', fn, { url: cleanUrl(location.href) }); } catch (e) {}
      return ret;
    };
  });
  window.addEventListener('popstate', function () { push('nav', 'popstate', { url: cleanUrl(location.href) }); });
  window.addEventListener('hashchange', function () { push('nav', 'hashchange', { url: cleanUrl(location.href) }); });
  document.addEventListener('visibilitychange', function () { push('life', 'visibility', { hidden: document.hidden }); });
  window.addEventListener('online', function () { push('life', 'online', {}); });
  window.addEventListener('offline', function () { push('life', 'offline', {}); });
  window.addEventListener('load', function () { push('life', 'window_load', {}); });

  window.diagLog = function (tag, data) { push('app', tag, data); };

  function getContext() {
    var acc = null, sess = null;
    try { acc = JSON.parse(localStorage.getItem('wb_account') || 'null'); } catch (e) {}
    try { sess = JSON.parse(localStorage.getItem('qiaohua_session') || 'null'); } catch (e) {}
    return {
      capturedAt: new Date().toISOString(),
      pageUrl: cleanUrl(location.href),
      ua: navigator.userAgent,
      platform: navigator.platform,
      language: navigator.language,
      screen: (window.screen ? (window.screen.width + 'x' + window.screen.height) : '') + '@' + (window.devicePixelRatio || 1),
      timezone: (Intl.DateTimeFormat().resolvedOptions() || {}).timeZone || '',
      online: navigator.onLine,
      account: acc ? { id: acc.id, username: acc.username, handle: acc.handle, role: acc.role } : null,
      session: sess ? { id: sess.id, role: sess.role } : null,
      hasSessionToken: !!localStorage.getItem('wb_session_token'),
      performance: (performance && performance.timing) ? { navStartAgoMs: Date.now() - performance.timing.navigationStart } : null
    };
  }

  window.diagLogStats = function () {
    var errors = 0, warns = 0, first = null, last = null;
    for (var i = 0; i < buf.length; i++) {
      if (buf[i].ty === 'error') errors++;
      else if (buf[i].ty === 'warn') warns++;
    }
    if (buf.length) { first = buf[0].t; last = buf[buf.length - 1].t; }
    return { count: buf.length, errors: errors, warns: warns, first: first, last: last };
  };

  window.diagLogCollect = function (budgetBytes) {
    flushNow();
    var budget = budgetBytes || 7 * 1024 * 1024;
    var ctx = getContext();
    var copy = buf.slice();
    var truncated = false;
    while (copy.length > 200 && (JSON.stringify({ meta: ctx, logs: copy }).length > budget)) {
      truncated = true;
      // 优先丢弃最早的非错误日志
      var dropIdx = -1;
      for (var i = 0; i < copy.length; i++) {
        if (copy[i].ty !== 'error') { dropIdx = i; break; }
      }
      copy.splice(dropIdx >= 0 ? dropIdx : 0, Math.max(1, Math.floor(copy.length * 0.1)));
    }
    if (copy.length !== buf.length) truncated = true;
    return { meta: ctx, logs: copy, log_count: copy.length, truncated: truncated };
  };

  push('life', 'diag_init', { resumedFromStorage: buf.length, href: cleanUrl(location.href) });
})();
