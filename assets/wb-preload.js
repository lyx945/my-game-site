/* 全站秒开调度 v1（A+B 阶段）· 同源 CDN 主动预取，不使用 lazy
 * 1. 页面空闲时并发 3 路预热首屏/次级图片与音频，避免滚动到才加载。
 * 2. 音频/视频 large 文件设总流量上限，防止抢占首屏带宽；页面隐藏/离开即停。
 * 3. 暴露 window.wbPreload.warm(urls) 供交互预热阶段（C）调用。
 */
(function () {
  if (window.wbPreload) return;
  var MAX_CONC = 3, MAX_BYTES = 24 * 1024 * 1024, used = 0;
  var done = Object.create(null), queue = [], active = 0, stopped = false;
  var ASSET_RE = /\.(?:png|jpe?g|webp|gif|svg|avif|mp3|wav|ogg|m4a|woff2?|mp4|webm|json|mjs|js|css)(?:\?|$)/i;

  function isWarmable(url) {
    if (!url || typeof url !== 'string') return false;
    if (/^(?:data:|blob:|#|mailto:|javascript:)/i.test(url)) return false;
    if (url.indexOf(location.origin) !== 0 && url.charAt(0) !== '/') return false;
    return ASSET_RE.test(url.split('#')[0]);
  }
  function pump() {
    if (stopped || active >= MAX_CONC || !queue.length) return;
    var url = queue.shift();
    if (done[url]) return pump();
    done[url] = 1;
    active++;
    var ctl = typeof AbortController !== 'undefined' ? new AbortController() : null;
    try {
      fetch(url, { credentials: 'same-origin', mode: 'same-origin', signal: ctl ? ctl.signal : undefined })
        .then(function (r) {
          if (r.ok) {
            used += Number(r.headers.get('content-length') || 0);
            if (used > MAX_BYTES && ctl) ctl.abort();
          }
        })
        .catch(function () {})
        .finally(function () { active--; pump(); });
    } catch (e) { active--; pump(); }
  }
  function warm(list) {
    if (stopped) return;
    (Array.isArray(list) ? list : [list]).forEach(function (u) {
      if (!isWarmable(u)) return;
      try { u = new URL(u, location.href).href; } catch (e) { return; }
      if (done[u]) return;
      queue.push(u);
    });
    if (window.requestIdleCallback) requestIdleCallback(function () { pump(); }, { timeout: 2500 });
    else setTimeout(pump, 300);
  }
  function collectFromDom() {
    var urls = [], preloaded = new Set();
    document.querySelectorAll('link[rel="preload"][href]').forEach(function (l) { preloaded.add(l.href); });
    document.querySelectorAll('[data-prefetch],img[src],audio[src],video[src],source[src]').forEach(function (el) {
      var u = el.getAttribute('data-prefetch') || el.getAttribute('src');
      if (!u) return;
      try { if (!preloaded.has(new URL(u, location.href).href)) urls.push(u); } catch (e) {}
    });
    warm(urls);
  }
  function stop() { stopped = true; }
  window.addEventListener('pagehide', stop, { once: true });
  document.addEventListener('visibilitychange', function () { if (document.hidden) stop(); });
  window.wbPreload = { warm: warm, collectFromDom: collectFromDom, stop: stop };
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', function () { setTimeout(collectFromDom, 400); }, { once: true });
  } else setTimeout(collectFromDom, 400);
})();
