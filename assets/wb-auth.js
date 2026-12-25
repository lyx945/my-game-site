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
  function isAdmin() { var s = session(); return !!(s && (s.role === 'admin' || s.role === 'super_admin')); }

  function dlog(tag, obj) { try { if (window.diagLog) window.diagLog(tag, obj); } catch (e) {} }

  function saveSession(tokenStr, acc) {
    dlog('auth_save_session', { uid: acc && acc.id, username: acc && acc.username, handle: acc && acc.handle, role: acc && acc.role, tokenLen: tokenStr ? tokenStr.length : 0 });
    ls(LS_TOKEN, tokenStr);
    ls(LS_ACCOUNT, JSON.stringify(acc));
    ls(LS_SESSION, JSON.stringify({ id: acc.id, username: acc.username, role: acc.role }));
    try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: acc })); } catch (e) {}
  }
  function clearSession() {
    dlog('auth_clear_session', { reason: 'explicit_or_invalid' });
    ls(LS_TOKEN, null); ls(LS_ACCOUNT, null); ls(LS_SESSION, null);
    try { window.dispatchEvent(new CustomEvent('wb-auth-changed', { detail: null })); } catch (e) {}
  }

  /* 页面加载时：若 URL 带 wb_code，用一次性中转码换会话，然后清掉地址栏 */
  function exchangeFromUrl() {
    if (window.__wbExchangePromise) {
      return window.__wbExchangePromise.then(function (res) {
        if (!res || !res.ok || !res.token) { clearSession(); return null; }
        var next = window.__wbEarlyNext || '';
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
      if (!res || !res.ok || !res.token) { dlog('exchange_failed', res); clearSession(); return null; }
      saveSession(res.token, res.account);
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
      '.wb-uni-drop{position:absolute;top:46px;right:0;width:min(350px,92vw);background:#1c1814;border:1px solid rgba(216,180,108,.32);border-radius:16px;box-shadow:0 20px 60px rgba(0,0,0,.5);display:none;overflow:hidden;color:#f0ebe3}',
      '.wb-uni-drop.on{display:block}',
      '.wb-uni-dhead{display:flex;align-items:center;justify-content:space-between;padding:13px 16px;border-bottom:1px solid rgba(216,180,108,.14);font-size:13px;font-weight:600}',
      '.wb-uni-dhead button{border:none;background:none;color:#d8b46c;font-size:12px;cursor:pointer}',
      '.wb-uni-list{max-height:360px;overflow-y:auto}',
      '.wb-uni-item{padding:12px 16px;border-bottom:1px solid rgba(255,255,255,.05);font-size:12.5px;cursor:pointer;transition:background .2s;display:flex;gap:10px;align-items:flex-start}',
      '.wb-uni-item:hover{background:rgba(216,180,108,.07)}',
      '.wb-uni-item.unread{background:rgba(216,180,108,.04)}',
      '.wb-uni-ico{width:28px;height:28px;border-radius:9px;background:rgba(216,180,108,.12);display:grid;place-items:center;font-size:14px;flex:0 0 auto}',
      '.wb-uni-t{font-weight:600;color:#f0ebe3;line-height:1.4}',
      '.wb-uni-b{color:#9e9589;margin-top:3px;line-height:1.45;font-size:12px}',
      '.wb-uni-time{color:#7c7367;font-size:11px;margin-top:4px}'
    ].join('\n');
    document.head.appendChild(style);

    var wrap = document.createElement('div');
    wrap.id = 'wbUniWidget';
    wrap.className = 'wb-uni-wrap' + (posMode === 'bottom-right' ? ' wb-pos-br' : '');
    if (opts.slot) {
      var slotEl = typeof opts.slot === 'string' ? document.querySelector(opts.slot) : opts.slot;
      if (slotEl) { wrap.style.position = 'static'; slotEl.appendChild(wrap); } else { document.body.appendChild(wrap); }
    } else { document.body.appendChild(wrap); }
    wrap.innerHTML = '<button type="button" class="wb-uni-bell" id="wbUniBell" title="通知" style="display:none">🔔<span class="wb-uni-dot" id="wbUniDot"></span></button>'
      + '<button type="button" class="wb-uni-pill" id="wbUniPill" title="个人主页"><span class="wb-uni-av" id="wbUniAv">L</span><span class="wb-uni-name" id="wbUniName">登录</span></button>'
      + '<div class="wb-uni-drop" id="wbUniDrop"><div class="wb-uni-dhead"><span>消息通知</span><button type="button" id="wbUniReadAll">全部已读</button></div><div class="wb-uni-list" id="wbUniList"></div></div>';
    var lastUnread = 0;
    function renderPill() {
      var acc = isLoggedIn() ? account() : null;
      var av = document.getElementById('wbUniAv');
      document.getElementById('wbUniName').textContent = acc ? (acc.username || '用户') : '登录';
      if (acc && acc.avatar_url) av.innerHTML = '<img src="' + esc(acc.avatar_url) + '" alt="">';
      else { av.textContent = acc ? String(acc.username || 'U').slice(0, 1).toUpperCase() : 'L'; }
      document.getElementById('wbUniBell').style.display = acc ? 'grid' : 'none';
      if (!acc) { document.getElementById('wbUniDrop').classList.remove('on'); document.getElementById('wbUniDot').style.display = 'none'; }
    }

    function renderList(data) {
      var box = document.getElementById('wbUniList');
      var list = (data && data.list) || [];
      var icons = { follow: '👤', security: '🛡', merge: '🔄', group: '👥', system: '🔔' };
      if (!list.length) { box.innerHTML = '<div style="padding:28px;text-align:center;color:#9e9589;font-size:12.5px">暂无通知</div>'; return; }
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
            if (r && r.ok) {
              uniToast(act === 'approve' ? '已批准，对方已升级为普通管理员' : '已驳回该申请');
              loadBell();
            } else {
              uniToast((r && r.error) || '处理失败');
              loadBell();
            }
          }).catch(function () { btn.disabled = false; loadBell(); });
        };
      });
      box.querySelectorAll('.wb-uni-item').forEach(function (el) {
        el.onclick = function () {
          var link = el.getAttribute('data-link');
          api('mark_notifications_read', { ids: [el.getAttribute('data-id')] }).then(loadBell);
          if (link && el.getAttribute('data-kind') !== 'admin_apply') {
            try { var u = new URL(link, location.origin); if (u.origin === location.origin) location.href = u.pathname + u.search; } catch (e) {}
          }
        };
      });
    }

    function loadBell() {
      if (!isLoggedIn()) return;
      api('my_notifications').then(function (r) {
        if (!r || !r.ok) return;
        lastUnread = r.unread || 0;
        var dot = document.getElementById('wbUniDot');
        dot.style.display = lastUnread ? 'flex' : 'none';
        dot.textContent = lastUnread > 99 ? '99+' : String(lastUnread);
        renderList(r);
      }).catch(function () {});
    }

    document.getElementById('wbUniPill').onclick = function () {
      if (isLoggedIn()) goHome(); else goLogin();
    };
    document.getElementById('wbUniBell').onclick = function (e) {
      e.stopPropagation();
      var d = document.getElementById('wbUniDrop');
      d.classList.toggle('on');
      if (d.classList.contains('on')) loadBell();
    };
    document.getElementById('wbUniReadAll').onclick = function (e) {
      e.stopPropagation();
      api('mark_notifications_read', {}).then(loadBell);
    };
    document.addEventListener('click', function (e) {
      var d = document.getElementById('wbUniDrop');
      if (d && !wrap.contains(e.target)) d.classList.remove('on');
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
    signOut: signOut, updateProfile: updateProfile,
    profiles: profiles, profile: profile, searchUsers: searchUsers,
    requireLogin: requireLogin, clearSession: clearSession,
    mountAccountWidget: mountAccountWidget, roleBadgeHtml: roleBadgeHtml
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

  function maybeAutoMount() {
    startActiveHeartbeat();
    try {
      if (document.documentElement.getAttribute('data-wb-no-widget') !== null || document.body.getAttribute('data-wb-no-widget') !== null) return;
      if (document.getElementById('wbAuthBtn')) return; /* 页面自带胶囊按钮 */
      mountAccountWidget();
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
