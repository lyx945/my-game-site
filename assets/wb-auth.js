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

  /* ---------- API ---------- */
  function api(action, body, opts) {
    opts = opts || {};
    var headers = { 'apikey': KEY, 'Content-Type': 'application/json' };
    var token = ls(LS_TOKEN);
    if (token) headers['x-session-token'] = token;
    return fetch(BRIDGE, {
      method: 'POST',
      headers: headers,
      body: JSON.stringify(Object.assign({ action: action }, body || {}))
    }).then(function (r) { return r.json().catch(function () { return { ok: false, error: 'HTTP ' + r.status }; }); });
  }

  /* ---------- 登录跳转 ---------- */
  function loginUrl(next) {
    var u = new URL(HUB + '/');
    if (HUB_SHARECODE) u.searchParams.set('sharecode', HUB_SHARECODE);
    u.searchParams.set('return_to', location.origin);
    if (next) u.searchParams.set('next', next);
    return u.toString();
  }
  function bindUrl(ticket, next) {
    var u = new URL(HUB + '/');
    if (HUB_SHARECODE) u.searchParams.set('sharecode', HUB_SHARECODE);
    u.searchParams.set('mode', 'bind');
    u.searchParams.set('ticket', ticket);
    u.searchParams.set('return_to', location.origin);
    if (next) u.searchParams.set('next', next);
    return u.toString();
  }
  function goBind(ticket, next) {
    location.href = bindUrl(ticket, next);
  }
  function goLogin(next) {
    next = next || (location.pathname.replace(/^\//, '') + location.search);
    location.href = loginUrl(next);
  }
  function homePath(acc) {
    acc = acc || account();
    return acc && acc.handle ? '/' + acc.handle : null;
  }
  function goHome() {
    if (!isLoggedIn()) { goLogin(''); return; }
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
  function isAdmin() { var s = session(); return !!(s && s.role === 'admin'); }

  function saveSession(tokenStr, acc) {
    ls(LS_TOKEN, tokenStr);
    ls(LS_ACCOUNT, JSON.stringify(acc));
    ls(LS_SESSION, JSON.stringify({ id: acc.id, username: acc.username, role: acc.role }));
    try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: acc })); } catch (e) {}
  }
  function clearSession() {
    ls(LS_TOKEN, null); ls(LS_ACCOUNT, null); ls(LS_SESSION, null);
    try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: null })); } catch (e) {}
  }

  /* 页面加载时：若 URL 带 wb_code，用一次性中转码换会话，然后清掉地址栏 */
  function exchangeFromUrl() {
    var u = new URL(location.href);
    var code = u.searchParams.get('wb_code');
    if (!code) return Promise.resolve(null);
    u.searchParams.delete('wb_code');
    var next = u.searchParams.get('next') || '';
    u.searchParams.delete('next');
    history.replaceState(null, '', u.pathname + (u.search ? u.search : '') + u.hash);
    return api('exchange', { code: code }).then(function (res) {
      if (!res || !res.ok || !res.token) { clearSession(); return null; }
      saveSession(res.token, res.account);
      if (next && /^[\w\-./?=&%]+$/.test(next) && next.indexOf('//') !== 0) {
        var target = next.charAt(0) === '/' ? next : '/' + next;
        if (target !== location.pathname + location.search) { location.replace(target); return res.account; }
      }
      /* 回到本页：重载一次，让各页面模块读到新会话 */
      location.reload();
      return res.account;
    }).catch(function () { clearSession(); return null; });
  }

  /* 校验当前会话是否仍然有效（账号被注销/令牌过期时清本地） */
  function refresh() {
    if (!token()) return Promise.resolve(null);
    return api('me').then(function (res) {
      if (!res || !res.ok) { clearSession(); return null; }
      ls(LS_ACCOUNT, JSON.stringify(res.account));
      ls(LS_SESSION, JSON.stringify({ id: res.account.id, username: res.account.username, role: res.account.role }));
      return res.account;
    }).catch(function () { return account(); });
  }

  function signOut() {
    return api('signout').catch(function () {}).then(function () { clearSession(); });
  }

  function updateProfile(patch) {
    return api('update_profile', patch).then(function (res) {
      if (res && res.ok && res.account) {
        ls(LS_ACCOUNT, JSON.stringify(res.account));
        ls(LS_SESSION, JSON.stringify({ id: res.account.id, username: res.account.username, role: res.account.role }));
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

  window.wbAuth = {
    HUB: HUB, BRIDGE: BRIDGE,
    api: api, token: token, account: account, session: session,
    isLoggedIn: isLoggedIn, isAdmin: isAdmin,
    loginUrl: loginUrl, goLogin: goLogin, bindUrl: bindUrl, goBind: goBind, homePath: homePath, goHome: goHome,
    exchangeFromUrl: exchangeFromUrl, refresh: refresh,
    signOut: signOut, updateProfile: updateProfile,
    profiles: profiles, profile: profile, searchUsers: searchUsers,
    requireLogin: requireLogin, clearSession: clearSession
  };

  /* 模块就绪时广播一次，让早于 defer 脚本执行的内联脚本刷新登录按钮 */
  try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: account() })); } catch (e) {}

  /* 自动处理回调中转码 */
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', exchangeFromUrl);
  } else {
    exchangeFromUrl();
  }
})();
