/* device-track.js — 方案3：稳定设备ID + 每设备每天去重上报
   引入：<script defer src="/assets/device-track.js" data-path="/"></script>
   逻辑：
   1. 生成并持久化设备ID（localStorage 优先，清缓存后用设备特征哈希兜底）
   2. 采集完整画像（IP/地区/UA/屏幕/语言/时区/来源）
   3. 调 Supabase RPC report_device_visit，服务端按 (设备ID,日期,路径) 去重
*/
(function () {
  'use strict';
  var script = document.currentScript || (function () {
    var s = document.querySelectorAll('script[src*="device-track"]');
    return s.length ? s[s.length - 1] : null;
  })();
  var PAGE_PATH = (script && script.getAttribute('data-path')) || location.pathname || '/';

  var SB = 'https://znqiksqldqthcnlbrwzi.supabase.co';
  var KEY = 'sb_publishable_6xDYfTT4kSIpa5uzxO3WVg_UdTHsCyg';
  var HEAD = { 'apikey': KEY, 'Authorization': 'Bearer ' + KEY, 'Content-Type': 'application/json' };
  var ID_KEY = 'lyx_device_id_v1';

  // 简单稳定的字符串哈希（FNV-1a 32bit）
  function hash(str) {
    var h = 2166136261 >>> 0;
    for (var i = 0; i < str.length; i++) {
      h ^= str.charCodeAt(i);
      h = Math.imul(h, 16777619) >>> 0;
    }
    return ('00000000' + h.toString(16)).slice(-8);
  }
  function uuid() {
    if (window.crypto && crypto.randomUUID) return crypto.randomUUID();
    var b = new Uint8Array(16);
    if (window.crypto && crypto.getRandomValues) crypto.getRandomValues(b);
    else for (var i = 0; i < 16; i++) b[i] = Math.floor(Math.random() * 256);
    b[6] = (b[6] & 0x0f) | 0x40; b[8] = (b[8] & 0x3f) | 0x80;
    var h = Array.prototype.map.call(b, function (x) { return ('0' + x.toString(16)).slice(-2); }).join('');
    return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20);
  }
  function getDeviceId() {
    try {
      var id = localStorage.getItem(ID_KEY);
      if (id && id.length >= 8) return id;
    } catch (e) {}
    // localStorage 被清：用设备特征生成稳定 ID（同一设备仍可复现）
    var fp = [navigator.userAgent || '', navigator.language || '',
      (screen.width || 0) + 'x' + (screen.height || 0),
      (screen.colorDepth || 0), Intl.DateTimeFormat().resolvedOptions().timeZone || '',
      navigator.platform || ''].join('|');
    var id2 = 'fp-' + hash(fp);
    try { localStorage.setItem(ID_KEY, id2); } catch (e) {}
    return id2;
  }
  function deviceType(ua) {
    if (/iPad|Tablet/i.test(ua)) return '平板';
    if (/Mobi|Android|iPhone|iPod/i.test(ua)) return '手机';
    return '电脑';
  }
  function osOf(ua) {
    if (/Windows NT 10/i.test(ua)) return 'Windows 10/11';
    if (/Windows/i.test(ua)) return 'Windows';
    if (/Android/i.test(ua)) return 'Android';
    if (/iPhone|iPad|iOS/i.test(ua)) return 'iOS';
    if (/Mac OS X/i.test(ua)) return 'macOS';
    if (/Linux/i.test(ua)) return 'Linux';
    return '未知';
  }
  function browserOf(ua) {
    if (/MicroMessenger/i.test(ua)) return '微信';
    if (/Edg\//i.test(ua)) return 'Edge';
    if (/Chrome\//i.test(ua)) return 'Chrome';
    if (/Safari\//i.test(ua) && !/Chrome/i.test(ua)) return 'Safari';
    if (/Firefox\//i.test(ua)) return 'Firefox';
    return '其他';
  }

  function report(info) {
    var payload = {
      p_device_id: getDeviceId(),
      p_path: PAGE_PATH,
      p_ip: (info && info.ip) || null,
      p_ip_prefix: (info && info.ip_prefix) || null,
      p_region: (info && info.region) || null,
      p_device_type: deviceType(navigator.userAgent || ''),
      p_os: osOf(navigator.userAgent || ''),
      p_browser: browserOf(navigator.userAgent || ''),
      p_user_agent: (navigator.userAgent || '').slice(0, 600),
      p_language: navigator.language || null,
      p_screen: (screen.width || 0) + 'x' + (screen.height || 0),
      p_timezone: (function () { try { return Intl.DateTimeFormat().resolvedOptions().timeZone || null; } catch (e) { return null; } })(),
      p_referrer: document.referrer ? document.referrer.slice(0, 400) : null
    };
    fetch(SB + '/rest/v1/rpc/report_device_visit', {
      method: 'POST', headers: HEAD, body: JSON.stringify(payload), keepalive: true
    }).catch(function () {});
  }

  // 先取 IP/地区（1.5s 超时），再上报；失败也照常上报（画像少 IP 而已）
  var done = false;
  function finish(info) { if (done) return; done = true; report(info); }
  setTimeout(function () { finish(null); }, 1500);
  fetch(SB + '/functions/v1/get-ip', {
    method: 'POST', headers: HEAD, body: '{}'
  }).then(function (r) { return r.ok ? r.json() : null; })
    .then(function (d) {
      if (!d || !d.ip) return finish(null);
      var ip = d.ip;
      var prefix = ip.indexOf(':') >= 0
        ? ip.split(':').filter(Boolean).slice(0, 3).join(':') + ':x'
        : (function () { var p = ip.split('.'); return p.length === 4 ? p[0] + '.' + p[1] + '.x.x' : ip; })();
      finish({ ip: ip, ip_prefix: prefix, region: d.ip_location || null });
    })
    .catch(function () { finish(null); });
})();
