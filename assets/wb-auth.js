/* 303329.xyz 统一账号（WorkBuddy 云服务身份认证）
   - 登录在 WorkBuddy 中转页完成；本站只保存一次性中转码换来的会话令牌
   - 兼容旧代码：登录成功后仍写 qiaohua_session = {id, username, role}
   - 账号表已对 anon 关闭，所有账号读写都走 auth-bridge Edge Function */
(function () {
  'use strict';

  var BRIDGE = 'https://znqiksqldqthcnlbrwzi.supabase.co/functions/v1/auth-bridge';
  var KEY = 'sb_publishable_6xDYfTT4kSIpa5uzxO3WVg_UdTHsCyg';
  /* 登录中转页地址：发布后由 WorkBuddy 给出；裸根路径会 403，必须带 sharecode。
     可用 localStorage['wb_hub_url'] / ['wb_hub_sharecode'] 覆盖（重新发布后如链接变化可在此更新） */
  var HUB = (function () {
    try { return localStorage.getItem('wb_hub_url') || 'https://crs-account-hub.app.workbuddy.host'; }
    catch (e) { return 'https://crs-account-hub.app.workbuddy.host'; }
  })();
  var HUB_SHARECODE = (function () {
    try { return localStorage.getItem('wb_hub_sharecode') || 'U5YETJBSIC'; }
    catch (e) { return 'U5YETJBSIC'; }
  })();

  var LS_TOKEN = 'wb_session_token';
  var LS_SESSION = 'qiaohua_session';
  var LS_ACCOUNT = 'wb_account';

  function ls(k, v) {
    try {
      if (v === undefined) return localStorage.getItem(k);
      if (v === null) localStorage.removeItem(k); else localStorage.setItem(k, v);
    } catch (e) {}
    return null;
  }
  function readJSON(k) { try { return JSON.parse(ls(k) || 'null'); } catch (e) { return null; } }

  function timeoutSignal(ms) {
    try {
      if (typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function') return AbortSignal.timeout(ms);
      if (typeof AbortController !== 'undefined') {
        var c = new AbortController();
        setTimeout(function () { try { c.abort(); } catch (_) {} }, ms);
        return c.signal;
      }
    } catch (e) {}
    return undefined;
  }

  /* ---------- API ---------- */
  var CACHE_DIRTY_ACTIONS = {
    update_profile: 1, change_handle: 1, bind_verify: 1, unbind: 1, merge_confirm: 1,
    follow: 1, unfollow: 1, apply_admin: 1, review_admin_apply: 1, resign_admin: 1,
    revoke_session: 1, request_deletion: 1, cancel_deletion: 1
  };
  function api(action, body, opts) {
    opts = opts || {};
    var headers = { 'apikey': KEY, 'Content-Type': 'application/json' };
    var token = ls(LS_TOKEN);
    if (token) headers['x-session-token'] = token;
    return fetch(BRIDGE, {
      method: 'POST',
      headers: headers,
      priority: opts.priority || undefined,
      signal: opts.timeoutMs ? timeoutSignal(opts.timeoutMs) : undefined,
      body: JSON.stringify(Object.assign({ action: action }, body || {}))
    }).then(function (r) { return r.json().catch(function () { return { ok: false, error: 'HTTP ' + r.status }; }); })
      .then(function (res) {
        try {
          if (res && res.ok && CACHE_DIRTY_ACTIONS[action]) markProfileCacheDirty();
          if (action !== 'exchange' && res && !res.ok && res.error === '未登录或会话已过期' && token) clearSession();
        } catch (e) {}
        return res;
      });
  }

  /* ---------- 登录跳转 ---------- */
  function loginUrl(next) {
    var u = new URL(HUB + '/');
    if (HUB_SHARECODE) u.searchParams.set('sharecode', HUB_SHARECODE);
    u.searchParams.set('return_to', location.origin);
    if (next) u.searchParams.set('next', next);
    return u.toString();
  }
  function bindUrl(ticket, next, purpose, kind) {
    var u = new URL(HUB + '/');
    if (HUB_SHARECODE) u.searchParams.set('sharecode', HUB_SHARECODE);
    u.searchParams.set('mode', 'bind');
    u.searchParams.set('ticket', ticket);
    if (purpose) u.searchParams.set('purpose', purpose);
    if (kind) u.searchParams.set('bind_kind', kind);
    u.searchParams.set('return_to', location.origin);
    if (next) u.searchParams.set('next', next);
    return u.toString();
  }
  /* 发起高影响操作前的本人二次验证（sudo）：跳中转页重新验证当前账号已绑方式 */
  function goSudo(nextPath) {
    next = nextPath || (location.pathname.replace(/^\//, '') + location.search);
    return api('start_bind', { next: next, purpose: 'sudo' }).then(function (r) {
      dlog('go_sudo_ticket', { ok: !!(r && r.ok), next: next });
      if (!r || !r.ok || !r.ticket) return { error: (r && r.error) || '发起安全验证失败' };
      location.href = bindUrl(r.ticket, next, 'sudo');
      return { ok: true };
    });
  }
  function goBind(ticket, next, kind) {
    location.href = bindUrl(ticket, next, '', kind);
  }
  function goLogin(next) {
    next = next || (location.pathname.replace(/^\//, '') + location.search);
    location.href = loginUrl(next);
  }
  /* 登录提速：全站统一预取 auth-hub 要用的自托管 SDK 与中转页，
     用户还没点登录时浏览器后台就拉好，点击后跳转秒开（2026-12-31） */
  var warmLoginFlowDone = false;
  function warmLoginFlow() {
    if (warmLoginFlowDone) return;
    warmLoginFlowDone = true;
    try {
      var l = document.createElement('link');
      l.rel = 'prefetch'; l.as = 'script'; l.href = '/assets/workbuddy-cloud-sdk.js';
      document.head.appendChild(l);
    } catch (e) {}
    try {
      var p = document.createElement('link');
      p.rel = 'prefetch'; p.href = '/auth-hub/';
      document.head.appendChild(p);
    } catch (e) {}
    try {
      var f = document.createElement('link');
      f.rel = 'dns-prefetch'; f.href = 'https://crs-account-hub.app.workbuddy.host';
      document.head.appendChild(f);
    } catch (e) {}
  }
  function homePath(acc) {
    acc = acc || account();
    return acc && acc.handle ? '/' + acc.handle : null;
  }
  function goHome() {
    if (!isLoggedIn()) { goLogin(''); return; }
    prewarmMyProfile(false);
    var cur = account();
    if (cur && cur.handle) { location.href = '/' + cur.handle; return; }
    refresh().then(function (acc) {
      var target = acc || account();
      var path = target && target.handle ? '/' + target.handle : null;
      if (path) location.href = path; else goLogin('');
    });
  }

  /* ---------- 会话 ---------- */
  function token() { return ls(LS_TOKEN); }
  function account() { return readJSON(LS_ACCOUNT); }
  function session() { return readJSON(LS_SESSION); }
  function isLoggedIn() { return !!token() && !!session(); }
  function isAdmin() { var s = session(); return !!(s && (s.role === 'admin' || s.role === 'super_admin')); }

  function dlog(tag, obj) { try { if (window.diagLog) window.diagLog(tag, obj); } catch (e) {} }

  function saveSession(tokenStr, acc) {
    var prevA = account();
    if (prevA && prevA.id && (!acc || prevA.id !== acc.id)) { try { clearProfileCaches(); } catch (e) {} }
    dlog('auth_save_session', { uid: acc && acc.id, username: acc && acc.username, handle: acc && acc.handle, role: acc && acc.role, tokenLen: tokenStr ? tokenStr.length : 0 });
    ls(LS_TOKEN, tokenStr);
    ls(LS_ACCOUNT, JSON.stringify(acc));
    ls(LS_SESSION, JSON.stringify({ id: acc.id, username: acc.username, role: acc.role }));
    try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: acc })); } catch (e) {}
  }
  function clearSession() {
    dlog('auth_clear_session', { reason: 'explicit_or_invalid' });
    ls(LS_TOKEN, null); ls(LS_ACCOUNT, null); ls(LS_SESSION, null);
    try { clearProfileCaches(); } catch (e) {}
    try { sessionStorage.removeItem('crs_sudo_return'); } catch (e) {}
    try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: null })); } catch (e) {}
  }

  /* 页面加载时：若 URL 带 wb_code，用一次性中转码换会话，然后清掉地址栏 */
  function exchangeFromUrl() {
    if (window.__wbExchangePromise) {
      return window.__wbExchangePromise.then(function (res) {
        if (!res || !res.ok || !res.token) {
          dlog('exchange_failed_keep_existing', res);
          if (!token()) clearSession();
          else {
            try { uniToast('登录链接已失效，已保留你当前的登录状态'); } catch (e) {}
            try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: account() })); } catch (e) {}
          }
          return account() || null;
        }
        var next = window.__wbEarlyNext || '';
        prewarmAfterLogin(res.account);
        if (next && /^[\w\-./?=&%]+$/.test(next) && next.indexOf('//') !== 0) {
          var target = next.charAt(0) === '/' ? next : '/' + next;
          if (target !== location.pathname + location.search) { location.replace(target); return res.account; }
        }
        if (document.body && document.body.getAttribute('data-wb-reload-on-login') === '1') { location.reload(); return res.account; }
        try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: res.account })); } catch (e) {}
        return res.account;
      });
    }
    var u = new URL(location.href);
    var code = u.searchParams.get('wb_code');
    if (!code) return Promise.resolve(null);
    u.searchParams.delete('wb_code');
    var next = u.searchParams.get('next') || '';
    u.searchParams.delete('next');
    history.replaceState(null, '', u.pathname + (u.search ? u.search : '') + u.hash);
    dlog('exchange_start', { hasNext: !!next });
    function doExchange(retryLeft) {
      return api('exchange', { code: code }).then(function (res) {
        if (res && res.ok && res.token) return res;
        // 网络/5xx 失败重试一次；若本地其实已有有效会话则不报错
        if (retryLeft > 0 && (!res || res.error !== '中转码无效或已过期，请重新登录')) {
          return new Promise(function (r) { setTimeout(r, 600); }).then(function () { return doExchange(retryLeft - 1); });
        }
        return res;
      }).catch(function () {
        if (retryLeft > 0) return new Promise(function (r) { setTimeout(r, 600); }).then(function () { return doExchange(retryLeft - 1); });
        return { ok: false };
      });
    }
    return doExchange(1).then(function (res) {
      if (!res || !res.ok || !res.token) {
        dlog('exchange_failed', res);
        if (!token()) clearSession();
        else { try { uniToast('登录链接已失效，已保留你当前的登录状态'); } catch (e) {} }
        return account() || null;
      }
      saveSession(res.token, res.account);
      prewarmAfterLogin(res.account);
      dlog('exchange_ok', { uid: res.account && res.account.id });
      if (next && /^[\w\-./?=&%]+$/.test(next) && next.indexOf('//') !== 0) {
        var target = next.charAt(0) === '/' ? next : '/' + next;
        if (target !== location.pathname + location.search) { location.replace(target); return res.account; }
      }
      // 个人主页/首页：无需整页 reload，直接广播登录态软刷新（节省 3~5 秒）
      var needReload = document.body && document.body.getAttribute('data-wb-reload-on-login') === '1';
      if (needReload) { location.reload(); return res.account; }
      try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: res.account })); } catch (e) {}
      return res.account;
    });
  }


  /* 跨标签页会话同步：其他标签页退出或切换账号时，本标签页立即同步（不会自己触发自己） */
  var _memTokenSync = ls(LS_TOKEN);
  window.addEventListener('storage', function (e) {
    try {
      if (e.key !== LS_TOKEN && e.key !== null) return;
      var cur = ls(LS_TOKEN);
      if (cur === _memTokenSync) return;
      _memTokenSync = cur;
      if (!cur) {
        clearSession();
        if (document.body && document.body.getAttribute('data-wb-reload-on-login') === '1') location.reload();
      } else {
        clearProfileCaches();
        try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: account() })); } catch (_) {}
        if (document.body && document.body.getAttribute('data-wb-reload-on-login') === '1') location.reload();
      }
    } catch (_) {}
  });

  /* 校验当前会话是否仍然有效（账号被注销/令牌过期时清本地） */
  function refresh() {
    if (!token()) return Promise.resolve(null);
    return api('me').then(function (res) {
      if (!res || !res.ok) { dlog('auth_refresh_failed', res); clearSession(); return null; }
      ls(LS_ACCOUNT, JSON.stringify(res.account));
      ls(LS_SESSION, JSON.stringify({ id: res.account.id, username: res.account.username, role: res.account.role }));
      return res.account;
    }).catch(function () { return account(); });
  }

  function signOut() {
    var uid = account() && account().id;
    dlog('auth_signout_start', { uid: uid });
    return api('signout', {}, { timeoutMs: 4000 }).catch(function () { return null; }).then(function () {
      clearSession();
      dlog('auth_signout_done', { uid: uid });
      return { ok: true };
    });
  }
  function logout(opts) {
    opts = opts || {};
    return signOut().then(function (r) {
      if (opts.redirect !== false) location.href = opts.redirect || '/';
      return r;
    });
  }

  /* ================= 个人主页数据缓存与提前预热 =================
     跨页面共享：登录换票/主界面空闲/悬停入口时把数据拉进 localStorage，
     进入个人主页立即用缓存秒开，同时在后台静默刷新最新数据。 */
  var PCACHE_PREFIX = 'wb_pcache_v1_';
  var PCACHE_FRESH_MS = 3 * 60 * 1000;      /* 3 分钟内视为新鲜，无需重复请求 */
  var PCACHE_HARD_MS = 30 * 60 * 1000;      /* 30 分钟内允许先渲染再后台更新 */
  var _memOwnCache = null;
  var _otherBundleCache = {};               /* 访问他人主页的会话内缓存 */
  var _bundleInflight = {};
  var _cacheEpoch = 0;
  var _prewarmTimer = null;
  var _prefetchedLinks = {};

  function _ownCacheLsKey(uid) { return PCACHE_PREFIX + String(uid || ''); }

  function getCachedProfileBundle() {
    try {
      var acc = account();
      if (!acc || !acc.id || !isLoggedIn()) return null;
      var wrap = _memOwnCache && _memOwnCache.uid === acc.id ? _memOwnCache : readJSON(_ownCacheLsKey(acc.id));
      if (!wrap || wrap.uid !== acc.id || !wrap.data || !wrap.ts) return null;
      var age = Date.now() - wrap.ts;
      if (age > PCACHE_HARD_MS) return null;
      if (wrap.data.pub && wrap.data.pub.profile && wrap.data.pub.profile.id !== acc.id) return null;
      _memOwnCache = wrap;
      return { data: wrap.data, ts: wrap.ts, age: age, fresh: age < PCACHE_FRESH_MS };
    } catch (e) { return null; }
  }

  var _lastPersistDataJson = null, _lastPersistAt = 0;
  function _writeOwnBundleCache(bundle) {
    try {
      var acc = account();
      if (!acc || !acc.id || !isLoggedIn()) return;
      if (bundle && bundle.me && bundle.me.id && bundle.me.id !== acc.id) return;
      if (bundle && bundle.pub && bundle.pub.profile && bundle.pub.profile.id !== acc.id) return;
      var wrap = { v: 1, uid: acc.id, ts: Date.now(), data: bundle };
      _memOwnCache = wrap;
      var persistData = Object.assign({}, bundle);
      if (bundle.overview) persistData.overview = Object.assign({}, bundle.overview, { sessions: null, _sessionsPending: true });
      persistData.auditLogs = null;
      var dataJson = JSON.stringify(persistData);
      var nowMs = wrap.ts;
      /* 指纹剔除每次变化的 serverTime 与秒级递减的剩余冷却秒数，数据本体没变就不重复写 localStorage */
      var fpObj = Object.assign({}, persistData, { serverTime: '' });
      if (fpObj.overview) fpObj.overview = Object.assign({}, fpObj.overview, { handleCooldownLeft: 0, mergeCooldownLeft: 0 });
      var fp = JSON.stringify(fpObj);
      if (_lastPersistDataJson !== fp || nowMs - _lastPersistAt > 60000) {
        ls(_ownCacheLsKey(acc.id), '{"v":1,"uid":' + JSON.stringify(acc.id) + ',"ts":' + nowMs + ',"data":' + dataJson + '}');
        _lastPersistDataJson = fp;
        _lastPersistAt = nowMs;
      }
      /* 顺手预热头像图片与主页 HTML 文档 */
      var av = bundle && bundle.pub && bundle.pub.profile && bundle.pub.profile.avatar_url;
      if (av) { try { var im = new Image(); im.decoding = 'async'; im.src = av; } catch (e) {} }
      var h = (bundle && bundle.me && bundle.me.handle) || acc.handle;
      if (h) prefetchHtmlPath('/' + h);
    } catch (e) {}
  }

  function clearProfileCaches() {
    _cacheEpoch++;
    _memOwnCache = null;
    _lastPersistDataJson = null;
    _lastPersistAt = 0;
    _otherBundleCache = {};
    _bundleInflight = {};
    try {
      var keys = [];
      for (var i = 0; i < localStorage.length; i++) {
        var k = localStorage.key(i);
        if (k && k.indexOf(PCACHE_PREFIX) === 0) keys.push(k);
      }
      keys.forEach(function (k) { localStorage.removeItem(k); });
    } catch (e) {}
  }

  function markProfileCacheDirty() {
    try {
      if (_memOwnCache) _memOwnCache.ts = 0;
      var acc = account();
      if (acc && acc.id) {
        var w = readJSON(_ownCacheLsKey(acc.id));
        if (w) { w.ts = 0; ls(_ownCacheLsKey(acc.id), JSON.stringify(w)); }
      }
      _otherBundleCache = {};
    } catch (e) {}
  }

  function prefetchHtmlPath(path) {
    if (!path || _prefetchedLinks[path] || !document.head) return;
    _prefetchedLinks[path] = 1;
    try {
      var l = document.createElement('link');
      l.rel = 'prefetch'; l.href = path; l.as = 'document';
      document.head.appendChild(l);
    } catch (e) {}
  }

  /* 交互预热（v39）：鼠标悬停/按下/触摸/聚焦同源链接即预取目标页 + 关键资源清单，
     点下去时 HTML 与图片/音频/模块已在浏览器缓存中，做到点击进入秒开。 */
  var _warmManifest = null, _warmNavInit = false, _warmLast = '';
  function loadWarmManifest() {
    if (_warmManifest) return _warmManifest;
    _warmManifest = fetch('/assets/page-manifest.json', { credentials: 'same-origin' })
      .then(function (r) { return r.ok ? r.json() : {}; }).catch(function () { return {}; });
    return _warmManifest;
  }
  function warmPage(path) {
    if (!path) return;
    try {
      if (path.indexOf(location.origin) === 0) path = new URL(path).pathname;
    } catch (e) {}
    path = String(path).split('?')[0].split('#')[0];
    prefetchHtmlPath(path);
    var name = path.replace(/^\//, '').replace(/\.html$/, '').replace(/\/$/, '') || 'index';
    loadWarmManifest().then(function (m) {
      var list = m[name] || [];
      if (!list.length) return;
      if (window.wbPreload && window.wbPreload.warm) window.wbPreload.warm(list);
      else list.forEach(function (u) {
        if (!_prefetchedLinks[u] && document.head) {
          _prefetchedLinks[u] = 1;
          var l = document.createElement('link');
          l.rel = 'prefetch'; l.href = u; document.head.appendChild(l);
        }
      });
    });
  }
  function initWarmNav() {
    if (_warmNavInit) return;
    _warmNavInit = true;
    function check(e) {
      if (!e.target || !e.target.closest) return;
      var w = e.target.closest('[data-warm]');
      if (w) {
        var wh = w.getAttribute('data-warm') || '';
        if (wh && wh.indexOf(location.origin) === 0 && wh !== _warmLast) {
          _warmLast = wh;
          warmPage(wh);
        }
      }
      var a = e.target.closest('a[href]');
      if (!a) return;
      var href = a.getAttribute('href') || '';
      if (!href || href.charAt(0) === '#' || /^(?:mailto:|tel:|javascript:)/i.test(href)) return;
      if (href.indexOf(location.origin) !== 0 && href.charAt(0) !== '/') return;
      if (href === _warmLast) return;
      _warmLast = href;
      warmPage(href);
    }
    ['pointerover', 'pointerdown', 'touchstart', 'focusin'].forEach(function (ev) {
      document.addEventListener(ev, check, { passive: true });
    });
  }

  /* 拉取个人主页全量数据包（本人含全部私有栏目；handle 指定他人时含公开资料/动态/成员） */
  function fetchProfileBundle(handle, opts) {
    opts = opts || {};
    if (!isLoggedIn()) return Promise.resolve(null);
    var acc = account();
    var h = String(handle || acc.handle || '').trim().toLowerCase();
    var selfH = String(acc.handle || '').toLowerCase();
    var isOwnReq = !h || h === selfH;
    var key = String(acc.id) + ':' + (isOwnReq ? '@self' : h);

    /* 内联换票脚本提前发出的打包请求：统一接入本请求池，避免同一时刻打两次 */
    if (!_bundleInflight[key] && isOwnReq && window.__wbEarlyBundlePromise) {
      var earlyP = window.__wbEarlyBundlePromise;
      window.__wbEarlyBundlePromise = null;
      var epochE = _cacheEpoch;
      _bundleInflight[key] = Promise.resolve(earlyP).then(function (res) {
        if (res && res.ok) {
          if (epochE === _cacheEpoch) _writeOwnBundleCache(res);
          return res;
        }
        return { ok: false, error: 'early_bundle_failed' };
      }).catch(function () { return { ok: false, error: 'early_bundle_failed' }; }).then(function (r) {
        delete _bundleInflight[key];
        return r;
      });
      return _bundleInflight[key];
    }

    if (!opts.force) {
      if (isOwnReq) {
        var c = getCachedProfileBundle();
        if (c && c.fresh) return Promise.resolve(c.data);
      } else if (_otherBundleCache[key] && Date.now() - _otherBundleCache[key].ts < PCACHE_FRESH_MS) {
        return Promise.resolve(_otherBundleCache[key].data);
      }
    }
    if (_bundleInflight[key]) return _bundleInflight[key];
    var ep = _cacheEpoch;
    _bundleInflight[key] = api('profile_bootstrap', h ? { handle: h } : {}, { timeoutMs: 15000, priority: 'high' })
      .then(function (res) {
        if (res && res.ok) {
          if (ep === _cacheEpoch) {
            if (isOwnReq || (res.pub && res.pub.isSelf)) _writeOwnBundleCache(res);
            else _otherBundleCache[key] = { ts: Date.now(), data: res };
          }
          return res;
        }
        return res || { ok: false, error: 'empty' };
      }).catch(function (e) {
        return { ok: false, error: 'network_or_timeout' };
      }).then(function (res) {
        delete _bundleInflight[key];
        return res;
      });
    return _bundleInflight[key];
  }

  /* 后台预热：不阻塞当前页面交互 */
  function prewarmMyProfile(force) {
    if (!isLoggedIn()) return Promise.resolve(null);
    if (navigator.connection && navigator.connection.saveData) return Promise.resolve(null);
    var acc = account();
    prefetchHtmlPath('/u.html');
    if (acc && acc.handle) prefetchHtmlPath('/' + acc.handle);
    return fetchProfileBundle('', { force: !!force }).then(function (r) {
      dlog('profile_prewarm_done', { ok: !!(r && r.ok) });
      return r;
    }).catch(function () { return null; });
  }

  function prewarmAfterLogin(acc) {
    try {
      if (!acc) return;
      /* 登录刚成功立即拉一次，并预取主页文档；若马上跳走也不影响新页继续读缓存 */
      _writeAccountHandleIfMissing(acc);
      prewarmMyProfile(true);
    } catch (e) {}
  }

  function _writeAccountHandleIfMissing(acc) {
    if (!acc || !acc.handle) return;
    try { if (!localStorage.getItem(LS_ACCOUNT)) ls(LS_ACCOUNT, JSON.stringify(acc)); } catch (e) {}
  }

  function schedulePrewarm(delay) {
    clearTimeout(_prewarmTimer);
    _prewarmTimer = setTimeout(function () {
      if (!isLoggedIn()) return;
      prewarmMyProfile(false);
    }, delay == null ? 500 : delay);
  }

  /* 鼠标移到个人主页链接或头像胶囊上时提前准备 */
  document.addEventListener('pointerover', function (e) {
    try {
      if (!isLoggedIn()) return;
      var t = e.target;
      if (!t || !t.closest) return;
      if (t.closest('#wbUniPill') || t.closest('#wbAuthBtn') || t.closest('#topMyHomeBtn')) { prewarmMyProfile(false); return; }
      var a = t.closest('a[href]');
      if (!a) return;
      var u = new URL(a.getAttribute('href'), location.origin);
      if (u.origin !== location.origin) return;
      var m = u.pathname.match(/^\/([a-zA-Z0-9]{8})\/?$/);
      if (!m) return;
      prefetchHtmlPath(u.pathname);
      var own = account();
      if (own && own.handle && m[1].toLowerCase() === own.handle.toLowerCase()) prewarmMyProfile(false);
    } catch (e) {}
  }, { passive: true });

  function updateProfile(patch) {
    return api('update_profile', patch).then(function (res) {
      if (res && res.ok && res.account) {
        ls(LS_ACCOUNT, JSON.stringify(res.account));
        ls(LS_SESSION, JSON.stringify({ id: res.account.id, username: res.account.username, role: res.account.role }));
        /* 本地立即同步缓存，下次打开主页马上看到新资料 */
        try {
          var c = getCachedProfileBundle();
          if (c) {
            if (c.data.pub && c.data.pub.profile) c.data.pub.profile = Object.assign({}, c.data.pub.profile, res.account);
            if (c.data.overview) c.data.overview.account = res.account;
            _writeOwnBundleCache(c.data);
          }
        } catch (e) {}
        prewarmMyProfile(true);
        try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: res.account })); } catch (e) {}
      }
      return res;
    });
  }

  /* ---------- 账号显示信息（替代原先直接读 accounts 表） ---------- */
  var profileCache = {};
  function profiles(ids) {
    ids = (ids || []).filter(function (x) { return !!x; });
    var missing = ids.filter(function (id) { return !profileCache[id]; });
    var p = missing.length ? api('profiles_batch', { ids: missing }).then(function (res) {
      if (res && res.ok) (res.profiles || []).forEach(function (x) { profileCache[x.id] = x; });
      return ids.map(function (id) { return profileCache[id] || null; });
    }) : Promise.resolve(ids.map(function (id) { return profileCache[id] || null; }));
    return p;
  }
  function profile(id) { return profiles([id]).then(function (a) { return a[0]; }); }
  function searchUsers(q) { return api('search_users', { q: q }).then(function (r) { return (r && r.ok) ? (r.users || []) : []; }); }

  /* ---------- 门禁：未登录时跳登录页 ---------- */
  function requireLogin(opts) {
    opts = opts || {};
    if (isLoggedIn()) return true;
    if (opts.redirect === false) return false;
    goLogin(opts.next);
    return false;
  }


  /* ================= 全站统一账号胶囊 + 通知铃铛 ================= */
  function timeAgo(iso) {
    var t = Date.now() - new Date(iso).getTime();
    if (t < 60000) return '刚刚';
    if (t < 3600000) return Math.floor(t / 60000) + ' 分钟前';
    if (t < 86400000) return Math.floor(t / 3600000) + ' 小时前';
    return Math.floor(t / 86400000) + ' 天前';
  }
  function uniToast(msg) {
    try {
      var el = document.createElement('div');
      el.style.cssText = 'position:fixed;bottom:28px;left:50%;transform:translateX(-50%);background:#272019;color:#f0ebe3;border:1px solid rgba(216,180,108,.5);padding:10px 18px;border-radius:11px;font-size:13px;z-index:999999;box-shadow:0 8px 30px rgba(0,0,0,.4)';
      el.textContent = msg; document.body.appendChild(el);
      setTimeout(function(){ if (el.parentNode) el.parentNode.removeChild(el); }, 2800);
    } catch (e) {}
  }
  function esc(s) { return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) { return ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]; }); }

  /* ---------- 共享账号下拉菜单：个人主页 / 账号设置 / 退出登录 ---------- */
  function closeAccountMenu() {
    var m = document.getElementById('wbQuickMenu');
    if (m) {
      if (m._onDoc) document.removeEventListener('click', m._onDoc);
      if (m._onKey) document.removeEventListener('keydown', m._onKey);
      if (m._onResize) window.removeEventListener('resize', m._onResize);
      m.remove();
    }
  }
  function openAccountMenu(anchorEl, opts) {
    opts = opts || {};
    warmLoginFlow();
    if (!isLoggedIn()) { goLogin(); return; }
    prewarmMyProfile(false);
    var existing = document.getElementById('wbQuickMenu');
    if (existing) {
      var same = existing._anchor === anchorEl;
      closeAccountMenu();
      if (same) return;
    }
    var acc = account() || {};
    var menu = document.createElement('div');
    menu.id = 'wbQuickMenu';
    menu._anchor = anchorEl || null;
    menu.style.cssText = 'position:fixed;z-index:999999;width:262px;max-width:calc(100vw - 20px);background:#1c1814;border:1px solid rgba(216,180,108,.38);border-radius:16px;box-shadow:0 20px 60px rgba(0,0,0,.55);padding:10px;color:#f0ebe3;font-family:-apple-system,BlinkMacSystemFont,"PingFang SC","Microsoft YaHei",sans-serif;box-sizing:border-box';
    var avHtml = acc.avatar_url
      ? '<img src="' + esc(acc.avatar_url) + '" alt="" style="width:100%;height:100%;object-fit:cover">'
      : esc((acc.username || 'U').slice(0, 1).toUpperCase());
    var itemBase = 'display:flex;align-items:center;gap:10px;width:100%;text-align:left;border-radius:10px;font-size:13.5px;cursor:pointer;font-family:inherit;min-height:44px;padding:10px 12px;box-sizing:border-box;-webkit-tap-highlight-color:transparent;';
    menu.innerHTML =
      '<div style="padding:6px 10px 12px;border-bottom:1px solid rgba(216,180,108,.14);margin-bottom:8px;display:flex;align-items:center;gap:10px">' +
        '<div style="width:36px;height:36px;border-radius:50%;overflow:hidden;background:linear-gradient(135deg,#e6c57f,#b48b3f);color:#1b1612;font-weight:700;display:grid;place-items:center;flex:0 0 auto;font-size:14px">' + avHtml + '</div>' +
        '<div style="min-width:0">' +
          '<div style="font-weight:700;font-size:14px;display:flex;align-items:center;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;max-width:160px">' + esc(acc.username || '用户') + roleBadgeHtml(acc.role, true) + '</div>' +
          '<div style="font-size:11.5px;color:#9e9589;margin-top:3px;font-family:ui-monospace,monospace">303号 ' + esc(acc.handle || '') + '</div>' +
        '</div>' +
      '</div>' +
      '<button type="button" data-qm="home" style="' + itemBase + 'border:0;background:rgba(216,180,108,.1);color:#f0ebe3;font-weight:600;margin-bottom:4px">🏠 进入个人主页</button>' +
      '<button type="button" data-qm="settings" style="' + itemBase + 'border:0;background:transparent;color:#e5ddd0;margin-bottom:4px">⚙️ 账号设置</button>' +
      (opts.chat ? '<button type="button" data-qm="chat" style="' + itemBase + 'border:0;background:transparent;color:#e5ddd0;margin-bottom:4px">💬 去聊天</button>' : '') +
      '<div style="height:1px;background:rgba(255,255,255,.08);margin:4px 0 8px"></div>' +
      '<button type="button" data-qm="logout" style="' + itemBase + 'border:1px solid rgba(226,104,92,.32);background:rgba(226,104,92,.08);color:#f07b70;font-weight:600">⏻ 退出登录</button>';
    document.body.appendChild(menu);
    var r = anchorEl && anchorEl.getBoundingClientRect ? anchorEl.getBoundingClientRect() : { right: window.innerWidth - 16, bottom: 52 };
    var mw = Math.min(262, window.innerWidth - 20);
    var left = Math.max(10, Math.min(window.innerWidth - mw - 10, r.right - mw));
    var mh = menu.offsetHeight || 260;
    var top = r.bottom + 10;
    if (top + mh > window.innerHeight - 10) top = Math.max(10, window.innerHeight - mh - 10);
    menu.style.left = left + 'px';
    menu.style.top = top + 'px';

    menu.querySelector('[data-qm="home"]').onclick = function () { closeAccountMenu(); goHome(); };
    menu.querySelector('[data-qm="settings"]').onclick = function () {
      closeAccountMenu();
      if (typeof opts.onSettings === 'function') { opts.onSettings(); return; }
      var cur = account();
      if (cur && cur.handle) location.href = '/' + cur.handle + '?tab=settings';
      else goHome();
    };
    var qmChat = menu.querySelector('[data-qm="chat"]');
    if (qmChat) qmChat.onclick = function () { closeAccountMenu(); location.href = '/chat.html'; };
    menu.querySelector('[data-qm="logout"]').onclick = function (ev) {
      ev.stopPropagation();
      var b = menu.querySelector('[data-qm="logout"]');
      b.disabled = true; b.textContent = '正在退出…';
      logout({ redirect: '/' });
    };
    menu._openedAt = Date.now();
    menu._onDoc = function (ev) {
      if (Date.now() - menu._openedAt < 80) return;
      if (!menu.contains(ev.target) && (!anchorEl || !anchorEl.contains(ev.target))) closeAccountMenu();
    };
    menu._onKey = function (ev) { if (ev.key === 'Escape') closeAccountMenu(); };
    menu._onResize = function () { closeAccountMenu(); };
    document.addEventListener('click', menu._onDoc);
    document.addEventListener('keydown', menu._onKey);
    window.addEventListener('resize', menu._onResize, { passive: true });
  }

  var SB_URL = 'https://znqiksqldqthcnlbrwzi.supabase.co';
  function rest(path, method, body) {
    var headers = { 'apikey': KEY, 'Authorization': 'Bearer ' + KEY, 'Content-Type': 'application/json' };
    var tok = ls(LS_TOKEN);
    if (tok) headers['x-crs-session'] = tok;
    return fetch(SB_URL + '/rest/v1/' + path, {
      method: method || 'GET', headers: headers,
      body: body === undefined ? undefined : JSON.stringify(body)
    }).then(function (r) {
      if (!r.ok) return r.text().then(function (t) { return { data: null, error: 'HTTP ' + r.status + ' ' + t.slice(0, 160) }; });
      return r.text().then(function (t) { return { data: t ? JSON.parse(t) : null, error: null }; });
    }).catch(function (e) { return { data: null, error: String(e && e.message || e) }; });
  }
  var SYS_FAQ = [
    { keys: ['忘记密码','忘了密码','密码忘了','找回密码','密码忘记','重置密码'], answer: '您好，如果您忘记了登录密码，请通过站长邮箱联系站长协助处理。站长邮箱：2442311042@qq.com。' },
    { keys: ['有效期','过期','删除','会删','保留多久','保存多久','文件还在','自动清除','清理'], answer: '您好，关于文件保存：本网站的文件没有设置有效期，上传到私聊或公共大厅的文件会一直保存，不会被系统自动删除。请您放心使用。' },
    { keys: ['邮箱','联系','QQ','邮件','站长'], answer: '您好，感谢咨询！站长的联系邮箱是：2442311042@qq.com。您可以通过该邮箱联系站长，我们会尽快回复您。' }
  ];
  function sysAutoReply(text) {
    var t = String(text || '').toLowerCase();
    for (var i = 0; i < SYS_FAQ.length; i++) {
      if (SYS_FAQ[i].keys.some(function (k) { return t.indexOf(k.toLowerCase()) >= 0; })) return SYS_FAQ[i].answer;
    }
    return '您好，我是系统助手。您可以咨询：站长邮箱、忘记密码、文件保存有效期等常见问题，我会自动为您解答。其他问题请留邮箱，站长看到后会联系您。';
  }
  function readSeenIds(uid) { try { var a = JSON.parse(ls('wb_sys_seen_' + uid) || '[]'); return Array.isArray(a) ? a : []; } catch (e) { return []; } }
  function writeSeenIds(uid, ids) { try { ls('wb_sys_seen_' + uid, JSON.stringify(ids)); } catch (e) {} }

  var openBellFn = null;
  function mountAccountWidget(opts) {
    opts = opts || {};
    if (document.getElementById('wbUniWidget')) return;
    var scriptEl = document.currentScript;
    var posMode = opts.pos || (scriptEl && scriptEl.getAttribute('data-wb-pos')) || '';
    if (!posMode) {
      var own = document.querySelector('script[src*="wb-auth.js"][data-wb-pos]');
      if (own) posMode = own.getAttribute('data-wb-pos');
    }
    var style = document.createElement('style');
    style.textContent = [
      '.wb-uni-wrap{position:fixed;top:14px;right:16px;z-index:9990;display:flex;align-items:center;gap:8px;font-family:-apple-system,BlinkMacSystemFont,"PingFang SC","Microsoft YaHei",sans-serif}',
      '.wb-uni-wrap.wb-pos-br{top:auto;bottom:58px;right:14px}',
      '.wb-uni-bell{width:38px;height:38px;border-radius:50%;border:1px solid rgba(216,180,108,.38);background:rgba(28,24,20,.88);backdrop-filter:blur(10px);color:#f0ebe3;cursor:pointer;display:grid;place-items:center;font-size:16px;position:relative;transition:.2s}',
      '.wb-uni-bell:hover{border-color:#d8b46c;transform:translateY(-1px)}',
      '.wb-uni-dot{position:absolute;top:-3px;right:-3px;min-width:18px;height:18px;padding:0 4px;border-radius:999px;background:#e05a4f;color:#fff;font-size:10px;font-weight:700;display:none;align-items:center;justify-content:center;line-height:18px;border:2px solid #1c1814}',
      '.wb-uni-pill{display:inline-flex;align-items:center;gap:8px;height:38px;padding:3px 13px 3px 3px;border-radius:999px;border:1px solid rgba(216,180,108,.42);background:rgba(28,24,20,.88);backdrop-filter:blur(10px);color:#f0ebe3;cursor:pointer;transition:all .25s ease;box-shadow:0 4px 18px rgba(0,0,0,.22)}',
      '.wb-uni-pill:hover{border-color:#d8b46c;transform:translateY(-1px);box-shadow:0 6px 20px rgba(216,180,108,.22)}',
      '.wb-uni-av{width:30px;height:30px;border-radius:50%;overflow:hidden;display:grid;place-items:center;background:linear-gradient(135deg,#e6c57f,#b48b3f);color:#1b1612;font-weight:700;font-size:13px;flex:0 0 auto}',
      '.wb-uni-av img{width:100%;height:100%;object-fit:cover}',
      '.wb-uni-name{font-size:13px;font-weight:500;max-width:110px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}',
      '.wb-uni-drop{position:absolute;top:46px;right:0;width:min(350px,92vw);max-width:calc(100vw - 16px);box-sizing:border-box;background:#1c1814;border:1px solid rgba(216,180,108,.32);border-radius:16px;box-shadow:0 20px 60px rgba(0,0,0,.5);display:none;overflow:hidden;color:#f0ebe3}',
      '.wb-uni-drop.on{display:block}',
      '.wb-uni-wrap.wb-pos-br .wb-uni-drop{top:auto;bottom:46px}',
      '.wb-uni-dhead{display:flex;align-items:center;justify-content:space-between;padding:13px 16px;border-bottom:1px solid rgba(216,180,108,.14);font-size:13px;font-weight:600}',
      '.wb-uni-dhead button{border:none;background:none;color:#d8b46c;font-size:12px;cursor:pointer}',
      '.wb-uni-list{max-height:360px;overflow-y:auto}',
      '.wb-uni-item{padding:12px 16px;border-bottom:1px solid rgba(255,255,255,.05);font-size:12.5px;cursor:pointer;transition:background .2s;display:flex;gap:10px;align-items:flex-start}',
      '.wb-uni-item:hover{background:rgba(216,180,108,.07)}',
      '.wb-uni-item.unread{background:rgba(216,180,108,.04)}',
      '.wb-uni-ico{width:28px;height:28px;border-radius:9px;background:rgba(216,180,108,.12);display:grid;place-items:center;font-size:14px;flex:0 0 auto}',
      '.wb-uni-t{font-weight:600;color:#f0ebe3;line-height:1.4}',
      '.wb-uni-b{color:#9e9589;margin-top:3px;line-height:1.45;font-size:12px}',
      '.wb-uni-time{color:#7c7367;font-size:11px;margin-top:4px}',
      '.wb-uni-tabs{display:flex;gap:4px;background:rgba(255,255,255,.06);border-radius:9px;padding:3px;margin-left:auto}',
      '.wb-uni-tabs button{border:none;background:transparent;color:#9e9589;font-size:11.5px;padding:4px 9px;border-radius:7px;cursor:pointer}',
      '.wb-uni-tabs button.on{background:rgba(216,180,108,.2);color:#f0ebe3;font-weight:600}',
      '.wb-uni-send{display:flex;gap:7px;padding:10px;border-top:1px solid rgba(216,180,108,.16)}',
      '.wb-uni-send input{flex:1;min-width:0;border:1px solid rgba(216,180,108,.3);background:rgba(255,255,255,.05);color:#f0ebe3;border-radius:9px;padding:8px 10px;font-size:12px;outline:none}',
      '.wb-uni-send button{border:none;border-radius:9px;background:#d8b46c;color:#1b1612;font-size:12px;font-weight:700;padding:0 13px;cursor:pointer}',
      '.wb-uni-msg{margin:7px 0;display:flex;flex-direction:column}',
      '.wb-uni-msg.user{align-items:flex-end}.wb-uni-msg.sys{align-items:flex-start}',
      '.wb-uni-msg .b{max-width:86%;padding:8px 11px;border-radius:11px;font-size:12px;line-height:1.55;white-space:pre-wrap;word-break:break-word}',
      '.wb-uni-msg.user .b{background:rgba(216,180,108,.22);color:#f0ebe3}',
      '.wb-uni-msg.sys .b{background:rgba(255,255,255,.06);color:#e6dccb}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-drop{background:#fffdf8;border-color:#e8e3d6;color:#211c17;box-shadow:0 20px 60px rgba(33,28,23,.18)}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-dhead{border-bottom-color:#eee8db;color:#211c17}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-tabs{background:#f2efe6}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-tabs button{color:#7a7369}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-tabs button.on{background:#f5ebd6;color:#8a6928}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-item{border-bottom-color:#f0ece2}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-item.unread{background:#faf6ec}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-item:hover{background:#f5ebd6}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-t{color:#211c17}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-b{color:#6d665c}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-time{color:#9a9287}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-ico{background:#f5ebd6}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-send{border-top-color:#eee8db}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-send input{background:#f7f5f0;border-color:#e2dac8;color:#211c17}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-send button{background:#a8853d;color:#fff}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-msg.user .b{background:#f5ebd6;color:#211c17}',
      'html[data-qh-theme="light"] #wbUniWidget .wb-uni-msg.sys .b{background:#f2f0e8;color:#453e35}'
    ].join('\n');
    document.head.appendChild(style);

    var wrap = document.createElement('div');
    wrap.id = 'wbUniWidget';
    wrap.className = 'wb-uni-wrap' + (posMode === 'bottom-right' ? ' wb-pos-br' : '');
    if (opts.slot) {
      var slotEl = typeof opts.slot === 'string' ? document.querySelector(opts.slot) : opts.slot;
      if (slotEl) { wrap.style.position = 'static'; slotEl.appendChild(wrap); } else { document.body.appendChild(wrap); }
    } else { document.body.appendChild(wrap); }
    /* 任何挂载路径（含页面显式挂载）都在空闲时预热登录链路 */
    if (document.readyState === 'complete') {
      if (window.requestIdleCallback) requestIdleCallback(function () { warmLoginFlow(); }, { timeout: 4000 });
      else setTimeout(warmLoginFlow, 1800);
    } else setTimeout(warmLoginFlow, 1800);
    wrap.innerHTML = '<button type="button" class="wb-uni-bell" id="wbUniBell" title="通知" style="display:none">🔔<span class="wb-uni-dot" id="wbUniDot"></span></button>'
      + '<button type="button" class="wb-uni-pill" id="wbUniPill" title="账号菜单：个人主页 / 退出登录"><span class="wb-uni-av" id="wbUniAv">L</span><span class="wb-uni-name" id="wbUniName">登录</span><span style="font-size:10px;color:#b8ae9f;margin-left:-2px">▾</span></button>'
      + '<div class="wb-uni-drop" id="wbUniDrop"><div class="wb-uni-dhead"><span id="wbUniHeadTitle">消息通知</span><div class="wb-uni-tabs"><button type="button" data-bell-tab="notify" class="on">通知</button><button type="button" data-bell-tab="system">系统消息</button><button type="button" data-bell-tab="assistant">系统助手</button></div><button type="button" id="wbUniReadAll">全部已读</button></div>'
      + '<div class="wb-uni-list" id="wbUniList"></div><div class="wb-uni-assistant" id="wbUniAssistant" style="display:none"><div class="wb-uni-list" id="wbUniChat"></div><div class="wb-uni-send"><input id="wbUniAsk" maxlength="2000" placeholder="咨询站长邮箱 / 密码 / 文件保存…"><button type="button" id="wbUniAskBtn">发送</button></div></div></div>';
    var lastUnread = 0, bellInflight = null, lastBellAt = 0, bellTab = 'notify';
    var bellData = { notices: [], sysNotices: [], sysChats: [], unreadNotify: 0 };
    function sysUnreadCount(acc) {
      if (!acc) return 0;
      var seen = readSeenIds(acc.id), n = 0;
      (bellData.sysNotices || []).forEach(function (x) { if (seen.indexOf(String(x.id)) < 0) n++; });
      var chatSeen = Number(ls('wb_syschat_seen_' + acc.id) || 0);
      (bellData.sysChats || []).forEach(function (c) {
        if (c.role === 'system' && new Date(c.created_at).getTime() > chatSeen) n++;
      });
      return n;
    }
    function updateBellDot() {
      var total = (bellData.unreadNotify || 0) + sysUnreadCount(account());
      lastUnread = total;
      var dot = document.getElementById('wbUniDot');
      if (dot) { dot.style.display = total ? 'flex' : 'none'; dot.textContent = total > 99 ? '99+' : String(total); }
    }
    function markSystemSeen() {
      var acc = account(); if (!acc) return;
      writeSeenIds(acc.id, (bellData.sysNotices || []).map(function (x) { return String(x.id); }));
      ls('wb_syschat_seen_' + acc.id, String(Date.now()));
      updateBellDot();
    }
    function openBell() {
      if (!isLoggedIn()) { goLogin(); return; }
      var d = document.getElementById('wbUniDrop');
      if (d) { d.classList.add('on'); fitDrop(); }
      document.body.classList.add('wb-bell-open');
      loadBell(true);
    }
    openBellFn = openBell;
    function switchBellTab(tab) {
      bellTab = tab;
      wrap.querySelectorAll('[data-bell-tab]').forEach(function (b) { b.classList.toggle('on', b.getAttribute('data-bell-tab') === tab); });
      document.getElementById('wbUniReadAll').style.display = tab === 'assistant' ? 'none' : '';
      document.getElementById('wbUniHeadTitle').textContent = tab === 'notify' ? '消息通知' : (tab === 'system' ? '系统消息' : '系统助手');
      document.getElementById('wbUniList').style.display = tab === 'assistant' ? 'none' : '';
      document.getElementById('wbUniAssistant').style.display = tab === 'assistant' ? '' : 'none';
      if (tab === 'system') {
        var acc = account(); if (acc) writeSeenIds(acc.id, (bellData.sysNotices || []).map(function (x) { return String(x.id); }));
        updateBellDot();
      }
      if (tab === 'assistant') {
        var a2 = account(); if (a2) ls('wb_syschat_seen_' + a2.id, String(Date.now()));
        updateBellDot();
        renderBellContent();
        setTimeout(function () { var i = document.getElementById('wbUniAsk'); if (i) i.focus(); }, 60);
      } else renderBellContent();
      try { fitDrop(); } catch (e) {}
    }
    function renderPill() {
      var acc = isLoggedIn() ? account() : null;
      var av = document.getElementById('wbUniAv');
      document.getElementById('wbUniName').textContent = acc ? (acc.username || '用户') : '登录';
      if (acc && acc.avatar_url) av.innerHTML = '<img src="' + esc(acc.avatar_url) + '" alt="">';
      else { av.textContent = acc ? String(acc.username || 'U').slice(0, 1).toUpperCase() : 'L'; }
      document.getElementById('wbUniBell').style.display = acc ? 'grid' : 'none';
      if (!acc) { document.getElementById('wbUniDrop').classList.remove('on'); document.getElementById('wbUniDot').style.display = 'none'; closeAccountMenu(); document.body.classList.remove('wb-bell-open'); }
    }

    function renderBellContent() {
      var box = document.getElementById('wbUniList');
      var chat = document.getElementById('wbUniChat');
      if (!box || !chat) return;
      if (bellTab === 'assistant') {
        var rows = bellData.sysChats || [];
        chat.innerHTML = rows.length ? rows.map(function (c) {
          return '<div class="wb-uni-msg ' + (c.role === 'system' ? 'sys' : 'user') + '"><div class="b">' + esc(c.content || '') + '</div></div>';
        }).join('') : '<div style="padding:24px;text-align:center;color:#9e9589;font-size:12.5px">您好，我是系统助手<br>可咨询站长邮箱、密码、文件保存等问题</div>';
        chat.scrollTop = chat.scrollHeight;
        return;
      }
      var list = bellTab === 'system'
        ? (bellData.sysNotices || []).map(function (n) {
            return { id: 'sysnotice_' + n.id, kind: 'system', title: '📢 系统通告', body: n.content || '', created_at: n.created_at, read_at: '1', link: '' };
          })
        : (bellData.list || []);
      var icons = { follow: '👤', security: '🛡', merge: '🔄', group: '👥', system: '🔔' };
      if (!list.length) { box.innerHTML = '<div style="padding:28px;text-align:center;color:#9e9589;font-size:12.5px">' + (bellTab === 'system' ? '暂无系统通告' : '暂无通知') + '</div>'; return; }
      box.innerHTML = list.map(function (n) {
        var extra = '';
        if (n.kind === 'admin_apply') {
          extra += '<div class="wb-role-badge" style="background:rgba(216,180,108,.14);border-color:rgba(216,180,108,.4);color:#d8b46c;margin:4px 0 0">申请审批</div>';
          if (n.apply && n.apply.reason) extra += '<div class="wb-uni-b" style="color:#d6ccb8;margin-top:4px">理由：' + esc(n.apply.reason) + '</div>';
          if (n.apply && n.apply.metrics) {
            var m = n.apply.metrics;
            extra += '<div class="wb-uni-time">检测：绑定 ' + (m.binds ? m.binds.count : '?') + '/3 · 注册 ' + (m.age ? m.age.days : '?') + '天 · 发言 ' + (m.activity ? m.activity.msgCount : '?') + '条 · 游戏 ' + (m.game ? m.game.count : 0) + ' 次</div>';
          }
          if (n.apply && n.apply.status === 'pending') {
            extra += '<div class="wb-apply-acts" style="display:flex;gap:8px;margin-top:8px"><button type="button" data-apply-act="approve" data-aid="' + esc(n.ref_id) + '" style="padding:4px 12px;border-radius:8px;border:none;background:linear-gradient(135deg,#e2c07c,#cfa252);color:#1b1612;font-weight:700;font-size:12px;cursor:pointer">批准</button><button type="button" data-apply-act="reject" data-aid="' + esc(n.ref_id) + '" style="padding:4px 12px;border-radius:8px;border:1px solid rgba(226,104,92,.5);background:transparent;color:#e2685c;font-size:12px;cursor:pointer">驳回</button></div>';
          } else if (n.apply) {
            extra += '<div class="wb-uni-time" style="color:#9e9589;margin-top:5px">' + (n.apply.status === 'approved' ? '✓ 已批准（对方已升级为管理员）' : '✗ 已驳回') + '</div>';
          }
        }
        return '<div class="wb-uni-item' + (n.read_at ? '' : ' unread') + '" data-id="' + esc(n.id) + '" data-kind="' + esc(n.kind || '') + '" data-link="' + esc(n.link || '') + '">'
          + '<div class="wb-uni-ico">' + (n.kind === 'admin_apply' ? '📋' : (icons[n.kind] || '🔔')) + '</div>'
          + '<div style="flex:1;min-width:0"><div class="wb-uni-t">' + esc(n.title) + '</div>'
          + (n.body && n.kind !== 'admin_apply' ? '<div class="wb-uni-b">' + esc(n.body) + '</div>' : '')
          + extra
          + '<div class="wb-uni-time">' + timeAgo(n.created_at) + (n.read_at ? '' : ' · 未读') + '</div></div></div>';
      }).join('');
      box.querySelectorAll('[data-apply-act]').forEach(function (btn) {
        btn.onclick = function (ev) {
          ev.stopPropagation();
          var act = btn.getAttribute('data-apply-act'), aid = btn.getAttribute('data-aid');
          btn.disabled = true; btn.textContent = '处理中…';
          api('review_admin_apply', { applyId: aid, decision: act }).then(function (r) {
            if (r && r.ok) uniToast(act === 'approve' ? '已批准，对方已升级为普通管理员' : '已驳回该申请');
            else uniToast((r && r.error) || '处理失败');
            loadBell(true);
          }).catch(function () { btn.disabled = false; loadBell(true); });
        };
      });
      box.querySelectorAll('.wb-uni-item').forEach(function (el) {
        el.onclick = function () {
          if (bellTab === 'system') return;
          var link = el.getAttribute('data-link');
          api('mark_notifications_read', { ids: [el.getAttribute('data-id')] }).then(function () { loadBell(true); });
          if (link && el.getAttribute('data-kind') !== 'admin_apply') {
            try { var u = new URL(link, location.origin); if (u.origin === location.origin) location.href = u.pathname + u.search; } catch (e) {}
          }
        };
      });
    }
    function loadBell(force) {
      if (!isLoggedIn()) return Promise.resolve();
      if (bellInflight) return bellInflight;
      if (!force && Date.now() - lastBellAt < 8000) return Promise.resolve();
      lastBellAt = Date.now();
      var acc = account();
      bellInflight = Promise.all([
        api('my_notifications'),
        rest('system_notices?select=*&order=created_at.desc&limit=100', 'GET'),
        acc ? rest('sys_chats?select=*&owner_id=eq.' + encodeURIComponent(acc.id) + '&order=created_at.asc&limit=200', 'GET') : Promise.resolve({ data: [] })
      ]).then(function (all) {
        var r = all[0] || {};
        bellData = { list: (r && r.list) || [], unreadNotify: (r && r.unread) || 0,
          sysNotices: (all[1] && all[1].data) || [], sysChats: (all[2] && all[2].data) || [] };
        updateBellDot();
        renderBellContent();
        try { fitDrop(); } catch (e) {}
        return r;
      }).catch(function () {}).then(function (r) { bellInflight = null; return r; });
      return bellInflight;
    }
    document.getElementById('wbUniPill').onclick = function (e) {
      e.stopPropagation();
      document.body.classList.remove('wb-bell-open');
      if (isLoggedIn()) { document.getElementById('wbUniDrop').classList.remove('on'); openAccountMenu(this); } else goLogin();
    };
    document.getElementById('wbUniBell').onclick = function (e) {
      e.stopPropagation();
      var d = document.getElementById('wbUniDrop');
      d.classList.toggle('on');
      document.body.classList.toggle('wb-bell-open', d.classList.contains('on'));
      if (d.classList.contains('on')) {
        fitDrop();
        loadBell(true);
      }
    };
    function fitDrop(){
      var d=document.getElementById('wbUniDrop');
      if(!d || !d.classList.contains('on')) return;
      var bell=document.getElementById('wbUniBell');
      var vw=window.innerWidth||document.documentElement.clientWidth||360;
      var vh=window.innerHeight||document.documentElement.clientHeight||640;
      var M=8;
      var w=Math.max(240,Math.min(350,vw-M*2));
      d.style.setProperty('position','fixed','important');
      d.style.setProperty('right','auto','important');
      d.style.setProperty('bottom','auto','important');
      d.style.setProperty('width',w+'px','important');
      d.style.setProperty('max-width','calc(100vw - 16px)','important');
      var ar=(bell&&bell.getBoundingClientRect&&bell.offsetParent)?bell.getBoundingClientRect():wrap.getBoundingClientRect();
      var left=ar.right-w;
      if(left<M)left=M;
      if(left+w>vw-M)left=vw-M-w;
      d.style.setProperty('left',Math.round(left)+'px','important');
      d.style.setProperty('top','0px','important');
      var lists=d.querySelectorAll('.wb-uni-list');
      Array.prototype.forEach.call(lists,function(l){l.style.maxHeight='360px';});
      var top=ar.bottom+8,h=d.offsetHeight||0;
      if(top+h>vh-M){
        var above=ar.top-8-h;
        if(above>=M)top=above;
        else{
          var over=top+h-(vh-M),mx=0;
          Array.prototype.forEach.call(lists,function(l){if(l.offsetParent)mx=Math.max(mx,l.offsetHeight);});
          Array.prototype.forEach.call(lists,function(l){l.style.maxHeight=Math.max(140,mx-over)+'px';});
          h=d.offsetHeight||0;
          top=Math.max(M,Math.min(top,vh-M-h));
        }
      }
      d.style.setProperty('top',Math.round(top)+'px','important');
      var maxL=0;
      Array.prototype.forEach.call(lists,function(l){if(l.offsetParent)maxL=Math.max(maxL,l.offsetHeight);});
      var avail=vh-top-M-((d.offsetHeight||0)-maxL)-8;
      Array.prototype.forEach.call(lists,function(l){l.style.maxHeight=Math.max(140,Math.min(360,avail))+'px';});
      h=d.offsetHeight||0;
      if(top+h>vh-M&&top>M)d.style.setProperty('top',Math.max(M,Math.round(vh-M-h))+'px','important');
    }
    window.addEventListener('resize',fitDrop);
    wrap.querySelectorAll('[data-bell-tab]').forEach(function (b) {
      b.onclick = function (e) { e.stopPropagation(); switchBellTab(b.getAttribute('data-bell-tab')); };
    });
    document.getElementById('wbUniReadAll').onclick = function (e) {
      e.stopPropagation();
      markSystemSeen();
      api('mark_notifications_read', {}).then(function(){ loadBell(true); });
    };
    function sendSysAsk() {
      var inp = document.getElementById('wbUniAsk');
      if (!inp) return;
      var text = String(inp.value || '').trim();
      if (!text || !isLoggedIn()) return;
      var acc = account();
      inp.value = '';
      var body = { owner_id: acc.id, owner_name: acc.username || '用户', role: 'user', content: text.slice(0, 2000) };
      rest('sys_chats', 'POST', body).then(function (r1) {
        if (r1.error) { inp.value = text; uniToast('发送失败：' + r1.error); return; }
        return rest('sys_chats', 'POST', { owner_id: acc.id, owner_name: '系统', role: 'system', content: sysAutoReply(text) });
      }).then(function (r2) {
        if (r2 && r2.error) uniToast('自动回复失败：' + r2.error);
        ls('wb_syschat_seen_' + acc.id, String(Date.now()));
        loadBell(true);
      });
    }
    document.getElementById('wbUniAskBtn').onclick = function (e) { e.stopPropagation(); sendSysAsk(); };
    document.getElementById('wbUniAsk').addEventListener('keydown', function (e) { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); sendSysAsk(); } });
    document.addEventListener('click', function (e) {
      var d = document.getElementById('wbUniDrop');
      if (d && !wrap.contains(e.target)) { d.classList.remove('on'); document.body.classList.remove('wb-bell-open'); }
    });
    window.addEventListener('wb-auth-changed', function () { renderPill(); loadBell(); });
    renderPill();
    loadBell();
    if (isLoggedIn()) refresh().then(function () { renderPill(); loadBell(); });
    setInterval(function () { if (isLoggedIn()) loadBell(); }, 45000);
  }



  /* ---------- 平台身份徽章：超级管理员=冰蓝切割钻石 / 管理员=琥珀金皇冠 ---------- */
  var DIAMOND_SVG = '<svg viewBox="0 0 24 24" width="11" height="11" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linejoin="round"><path d="M6 3h12l4 6-10 12L2 9l4-6z" fill="rgba(255,255,255,.32)"/><path d="M2 9h20M6 3l6 18 6-18"/></svg>';
  var CROWN_SVG = '<svg viewBox="0 0 24 24" width="12" height="12" fill="currentColor"><path d="M3 7l4.5 4L12 4l4.5 7L21 7l-2 12H5L3 7z"/></svg>';
  function injectBadgeCss() {
    if (document.getElementById('wbRoleBadgeCss')) return;
    var st = document.createElement('style');
    st.id = 'wbRoleBadgeCss';
    st.textContent = [
      '.wb-role-badge{display:inline-flex;align-items:center;gap:3px;vertical-align:middle;border-radius:999px;font-weight:600;line-height:1;white-space:nowrap;font-family:inherit;flex:0 0 auto;margin-left:5px}',
      '.wb-role-super{background:linear-gradient(135deg,rgba(94,234,212,.22),rgba(56,189,248,.24));border:1px solid rgba(56,189,248,.65);color:#5eead4;box-shadow:0 0 10px rgba(56,189,248,.28);padding:2px 7px;font-size:10.5px}',
      '.wb-role-admin{background:linear-gradient(135deg,rgba(245,158,11,.18),rgba(251,191,36,.14));border:1px solid rgba(245,158,11,.55);color:#fbbf24;padding:2px 6px;font-size:10.5px}',
      '.wb-role-super.wb-compact,.wb-role-admin.wb-compact{padding:2px 5px;font-size:10px;margin-left:4px}'
    ].join('\n');
    if (document.head) document.head.appendChild(st); else document.addEventListener('DOMContentLoaded', function(){ document.head.appendChild(st); });
  }
  function roleBadgeHtml(role, compact) {
    injectBadgeCss();
    if (role === 'super_admin') return '<span class="wb-role-badge wb-role-super' + (compact ? ' wb-compact' : '') + '" title="超级管理员">' + DIAMOND_SVG + (compact ? '' : '超级管理员') + '</span>';
    if (role === 'admin') return '<span class="wb-role-badge wb-role-admin' + (compact ? ' wb-compact' : '') + '" title="管理员">' + CROWN_SVG + (compact ? '' : '管理员') + '</span>';
    return '';
  }

  window.wbAuth = {
    HUB: HUB, BRIDGE: BRIDGE,
    api: api, token: token, account: account, session: session,
    isLoggedIn: isLoggedIn, isAdmin: isAdmin,
    loginUrl: loginUrl, goLogin: goLogin, bindUrl: bindUrl, goBind: goBind, goSudo: goSudo, homePath: homePath, goHome: goHome,
    exchangeFromUrl: exchangeFromUrl, refresh: refresh,
    signOut: signOut, logout: logout, updateProfile: updateProfile,
    profiles: profiles, profile: profile, searchUsers: searchUsers,
    requireLogin: requireLogin, clearSession: clearSession, timeoutSignal: timeoutSignal,
    prewarmMyProfile: prewarmMyProfile, fetchProfileBundle: fetchProfileBundle,
    getCachedProfileBundle: getCachedProfileBundle, markProfileCacheDirty: markProfileCacheDirty,
    prefetchHtmlPath: prefetchHtmlPath, warmPage: warmPage, openAccountMenu: openAccountMenu, closeAccountMenu: closeAccountMenu,
    mountAccountWidget: mountAccountWidget, roleBadgeHtml: roleBadgeHtml,
    openBell: function () { if (openBellFn) return openBellFn(); if (isLoggedIn()) goLogin(); },
    refreshBell: function () { return loadBell(true); }
  };

  /* 模块就绪时广播一次，让早于 defer 脚本执行的内联脚本刷新登录按钮 */
  try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: account() })); } catch (e) {}



  function startActiveHeartbeat() {
    function beat() {
      try {
        if (!isLoggedIn()) return;
        var last = Number(sessionStorage.getItem('crs_hb_last') || '0');
        if (Date.now() - last < 5 * 60 * 1000) return;
        sessionStorage.setItem('crs_hb_last', String(Date.now()));
        api('heartbeat_active', {}).catch(function(){});
      } catch (e) {}
    }
    setTimeout(beat, 12000);
    setInterval(beat, 5 * 60 * 1000);
  }

  window.addEventListener('wb-auth-changed', function (e) {
    if (e && e.detail && isLoggedIn()) schedulePrewarm(400);
  });

  function maybeAutoMount() {
    startActiveHeartbeat();
    initWarmNav();
    schedulePrewarm(500);
    try {
      if (document.documentElement.getAttribute('data-wb-no-widget') !== null || document.body.getAttribute('data-wb-no-widget') !== null) return;
      if (document.getElementById('wbAuthBtn')) return; /* 页面自带胶囊按钮 */
      mountAccountWidget();
      /* 空闲时预热登录链路：任何页面挂上账号组件后，后台拉好 SDK 与中转页 */
      if (document.readyState === 'complete') {
        if (window.requestIdleCallback) requestIdleCallback(function () { warmLoginFlow(); }, { timeout: 4000 });
        else setTimeout(warmLoginFlow, 1800);
      } else setTimeout(warmLoginFlow, 1800);
    } catch (e) {}
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', maybeAutoMount);
  else maybeAutoMount();

  /* 自动处理回调中转码 */
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', exchangeFromUrl);
  } else {
    exchangeFromUrl();
  }
})();
