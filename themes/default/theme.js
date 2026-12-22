/* 纸墨 · 主题脚本
 * 1) 明暗主题三态切换（自动 / 亮 / 暗）
 * 2) PJAX 客户端路由 + 内存预取：页面加载后预取视口内/悬停的同源链接，点击站内链接局部换页（像 SPA 一样瞬时），
 *    同步 <title>/canonical/og:url、主容器 class、页头导航当前项，并确保目标页的额外样式到位；后退/前进恢复滚动位置；
 *    取页失败（404/重定向/非 HTML）自动退回浏览器整页导航。排除 /admin /comment /search /feed /api /assets /media、带查询参数与文件链接。
 * 3) 页面级功能（代码块复制按钮、评论表单校验/时间戳/reply_to、正文图片淡入）初次加载与每次换页后都会执行（幂等）。
 * 4) RUM：<html data-rum="1"> 时离开页面用 sendBeacon 上报一次 Navigation Timing 分阶段耗时。
 * 无依赖；DOM 批量操作包进 requestAnimationFrame；无内联样式（CSP 合规）。
 */
(function () {
  'use strict';

  var html = document.documentElement;
  var raf = window.requestAnimationFrame || function (fn) { return setTimeout(fn, 0); };

  function ready(fn) {
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', fn, { once: true });
    else fn();
  }

  /* ------------------------------------------------------------ 1. 明暗主题切换（三态） */
  function initThemeToggle() {
    var b = document.querySelector('.theme-toggle');
    if (!b) return;
    var m = ['auto', 'light', 'dark'];
    var l = ['自动', '亮', '暗'];
    var k = 0;
    var s;
    try {
      s = localStorage.getItem('pagella.theme');
      if (s === 'light') k = 1;
      else if (s === 'dark') k = 2;
    } catch (e) { /* 忽略 */ }
    function apply() {
      if (k) html.dataset.theme = m[k]; else html.removeAttribute('data-theme');
      b.dataset.mode = m[k];
      b.setAttribute('aria-label', '主题：' + l[k]);
      for (var i = 0; i < 3; i++) b.children[i].hidden = i !== k;
    }
    b.addEventListener('click', function () {
      k = (k + 1) % 3;
      try {
        if (k) localStorage.setItem('pagella.theme', m[k]);
        else localStorage.removeItem('pagella.theme');
      } catch (e) { /* 忽略 */ }
      apply();
    });
    apply();
    b.hidden = false;
  }

  /* ------------------------------------------------------------ 2. 页面级功能（幂等，可重复调用） */
  function initPostFeatures() {
    var d = document;
    var i;
    // 评论表单时间戳防伪 + reply_to 预填
    var ts = d.querySelectorAll('input[name=_ts]');
    var n = Math.floor(Date.now() / 1000);
    for (i = 0; i < ts.length; i++) ts[i].value = n;
    var f = d.getElementById('comment-form');
    var p = d.querySelector('input[name=parent]');
    var q = null;
    try { q = new URLSearchParams(location.search).get('reply_to'); } catch (e) { /* 忽略 */ }
    if (q && /^\d+$/.test(q) && p && f) {
      p.value = q;
      var ta = f.querySelector('textarea[name=text]');
      if (ta) ta.focus();
    }
    // 评论表单前端校验（每个表单只绑定一次）
    var fs = d.querySelectorAll('form.comment-form');
    for (i = 0; i < fs.length; i++) {
      if (fs[i].dataset.pgBound) continue;
      fs[i].dataset.pgBound = '1';
      fs[i].addEventListener('submit', function (e) {
        var b = e.currentTarget;
        var a = b.querySelector('[name=author]');
        var m = b.querySelector('[name=mail]');
        var t = b.querySelector('[name=text]');
        if (a && !a.value.trim()) { e.preventDefault(); a.focus(); return; }
        if (m && m.value.indexOf('@') < 0) { e.preventDefault(); m.focus(); return; }
        if (t && !t.value.trim()) { e.preventDefault(); t.focus(); }
      });
    }
    // 代码块一键复制按钮（已包裹 .code-block 则跳过）
    function fb(v, c) {
      var a = d.createElement('textarea');
      a.value = v;
      a.style.position = 'fixed';
      a.style.opacity = 0;
      d.body.appendChild(a);
      a.select();
      try { if (d.execCommand('copy')) c(); } catch (e) { /* 忽略 */ }
      d.body.removeChild(a);
    }
    function cp(btn, v) {
      var c = function () {
        btn.textContent = '已复制';
        setTimeout(function () { btn.textContent = '复制'; }, 2000);
      };
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(v).then(c, function () { fb(v, c); });
      } else {
        fb(v, c);
      }
    }
    var pres = d.querySelectorAll('.prose pre');
    for (i = 0; i < pres.length; i++) {
      (function (pre) {
        if (pre.parentNode && pre.parentNode.classList.contains('code-block')) return;
        var w = d.createElement('div');
        w.className = 'code-block';
        pre.parentNode.insertBefore(w, pre);
        w.appendChild(pre);
        var b = d.createElement('button');
        b.type = 'button';
        b.className = 'code-copy';
        b.textContent = '复制';
        b.setAttribute('aria-label', '复制代码');
        var code = pre.querySelector('code');
        var v = code ? code.textContent : pre.textContent;
        b.addEventListener('click', function () { cp(b, v); });
        w.appendChild(b);
      })(pres[i]);
    }
    // 正文图片加载完成后淡入
    var imgs = d.querySelectorAll('.prose img');
    for (i = 0; i < imgs.length; i++) {
      (function (im) {
        function done() { try { im.classList.add('is-loaded'); } catch (e) { /* 忽略 */ } }
        if (im.complete && im.naturalWidth > 0) {
          done();
        } else {
          im.addEventListener('load', done, { once: true });
          im.addEventListener('error', done, { once: true });
          if ('decode' in im) im.decode().then(done).catch(function () {});
        }
      })(imgs[i]);
    }
  }

  /* ------------------------------------------------------------ 3. PJAX：预取 + 客户端路由 */
  var pjaxActive = false;
  var pageCache = {};        // pathname -> html 文本
  var pageCacheOrder = [];
  var pagePending = {};
  var prefetchSeen = {};
  var prefetchBudget = 6;   // 自动（视口内）预取预算：只预取正文区里真正进入视口的链接
  var prefetchGen = 0;      // 延迟启动代号：换页后作废还没跑的旧回调
  var prefetchIO = null;
  var PJAX_EXCLUDE = /^\/(admin|comment|search|feed|api|assets|media)(\/|$)/;
  var FETCH_TIMEOUT = 8000;  // 单次 PJAX fetch 超时（毫秒），超时中止并回退整页导航
  var navSeq = 0;            // 导航代次：后点优先，旧请求晚到/失败不再改页或跳转
  var loadingSeq = 0;        // 正在显示加载条的代次

  function beginLoading(seq) {
    loadingSeq = seq;
    html.classList.add('pjax-loading');
  }

  function endLoading(seq) {
    if (loadingSeq === seq) {
      loadingSeq = 0;
      html.classList.remove('pjax-loading');
    }
  }

  function pjaxUsable(u) {
    if (!u || u.origin !== location.origin) return false;
    if (PJAX_EXCLUDE.test(u.pathname)) return false;
    // 固定链接可能以 .html / .htm 结尾（如 /{year}/{month}/{slug}.html），属于页面而非静态资源；
    // 其余带扩展名的路径仍交给浏览器整页导航。
    if (/\.[a-z0-9]+$/i.test(u.pathname) && !/\.html?$/i.test(u.pathname)) return false;
    return true;
  }

  function cachePut(key, text) {
    if (pageCache[key] === undefined) pageCacheOrder.push(key);
    pageCache[key] = text;
    while (pageCacheOrder.length > 30) {
      var k0 = pageCacheOrder.shift();
      if (k0 !== key) delete pageCache[k0];
    }
  }

  function fetchPage(key) {
    if (pageCache[key] !== undefined) return Promise.resolve(pageCache[key]);
    if (pagePending[key]) return pagePending[key];
    var ctrl = window.AbortController ? new AbortController() : null;
    var timer = 0;
    if (ctrl) timer = setTimeout(function () { try { ctrl.abort(); } catch (e0) { /* 忽略 */ } }, FETCH_TIMEOUT);
    var opts = {
      credentials: 'same-origin',
      headers: { 'X-Requested-With': 'pjax' }
    };
    if (ctrl) opts.signal = ctrl.signal;
    var p = fetch(key, opts).then(function (r) {
      if (!r.ok || r.redirected) throw new Error('bad status ' + r.status);
      var ct = r.headers.get('content-type') || '';
      if (ct.indexOf('text/html') === -1) throw new Error('not html');
      return r.text();
    }).then(function (t) {
      if (timer) clearTimeout(timer);
      cachePut(key, t);
      delete pagePending[key];
      return t;
    }, function (err) {
      if (timer) clearTimeout(timer);
      delete pagePending[key];
      throw err;
    });
    pagePending[key] = p;
    return p;
  }

  function prefetchHref(rawHref, auto) {
    if (auto && prefetchBudget <= 0) return;
    if (!rawHref || rawHref.charAt(0) === '#') return;
    var u;
    try { u = new URL(rawHref, location.href); } catch (e) { return; }
    if (!pjaxUsable(u) || u.search) return;
    if (u.pathname === location.pathname) return;
    if (prefetchSeen[u.pathname]) return;
    prefetchSeen[u.pathname] = 1;
    if (auto) prefetchBudget--;
    fetchPage(u.pathname).catch(function () {});
  }

  function prefetchFromAnchor(a, auto) {
    if (!a || a.target === '_blank' || a.hasAttribute('download')) return;
    prefetchHref(a.getAttribute('href'), auto);
  }

  function observeLinksForPrefetch() {
    prefetchGen++;
    var gen = prefetchGen;
    if (prefetchIO) { try { prefetchIO.disconnect(); } catch (e) { /* 忽略 */ } prefetchIO = null; }
    prefetchBudget = 6;
    if (!pjaxActive || !('IntersectionObserver' in window)) return;
    // 省流量/2G 慢网下不自动预取（用户仍可悬停/焦点/触摸按需预取）
    var conn = navigator.connection || navigator.mozConnection || navigator.webkitConnection;
    if (conn && (conn.saveData || conn.effectiveType === 'slow-2g' || conn.effectiveType === '2g')) return;
    // 空档后再启动自动预取：不与首屏 CSS / LCP 抢带宽；只观察正文区（main）内真正进入视口的链接，预算 6 个。
    // 鼠标悬停/聚焦/触摸触发的按需预取（prefetchFromAnchor 不带 auto）不受预算限制。
    var begin = function () {
      if (gen !== prefetchGen || !pjaxActive || prefetchBudget <= 0) return;
      prefetchIO = new IntersectionObserver(function (entries) {
        for (var i = 0; i < entries.length; i++) {
          var en = entries[i];
          if (!en.isIntersecting) continue;
          try { prefetchIO.unobserve(en.target); } catch (e) { /* 忽略 */ }
          prefetchFromAnchor(en.target, true);
        }
      }, { rootMargin: '0px' });
      var anchors = document.querySelectorAll('main#main a[href]');
      for (var j = 0; j < anchors.length; j++) {
        var ah = anchors[j].getAttribute('href') || '';
        if (ah.charAt(0) === '/' && ah.charAt(1) !== '/' && !anchors[j].target) prefetchIO.observe(anchors[j]);
      }
    };
    if (window.requestIdleCallback) window.requestIdleCallback(begin, { timeout: 2000 });
    else setTimeout(begin, 1200);
  }

  /* 换页时确保目标页额外样式到位：
   *  - <link rel="stylesheet">（如 post.css）按 href 去重后补挂到 head；
   *  - 内联 <style>（如文章页 post-critical）通过构造样式表（CSSStyleSheet/adoptedStyleSheets）应用，避开 CSP nonce 问题。 */
  var appliedStyleText = {};
  (function () {
    if (!document.head) return;
    var st = document.head.querySelectorAll('style');
    for (var i = 0; i < st.length; i++) {
      var t = st[i].textContent || '';
      appliedStyleText[t.length + '|' + t.slice(0, 96)] = 1;
    }
  })();

  function ensureTargetStyles(doc) {
    if (!doc.head) return;
    var links = doc.head.querySelectorAll('link[rel="stylesheet"]');
    var cur = document.head.querySelectorAll('link[rel="stylesheet"]');
    for (var i = 0; i < links.length; i++) {
      var href = links[i].getAttribute('href');
      if (!href) continue;
      var exists = false;
      for (var j = 0; j < cur.length; j++) {
        if (cur[j].getAttribute('href') === href) { exists = true; break; }
      }
      if (exists) continue;
      var l = document.createElement('link');
      l.rel = 'stylesheet';
      l.href = href;
      document.head.appendChild(l);
    }
    var styles = doc.head.querySelectorAll('style');
    for (var k = 0; k < styles.length; k++) {
      var text = styles[k].textContent || '';
      var key = text.length + '|' + text.slice(0, 96);
      if (appliedStyleText[key]) continue;
      appliedStyleText[key] = 1;
      try {
        if ('adoptedStyleSheets' in document && window.CSSStyleSheet) {
          var sheet = new CSSStyleSheet();
          sheet.replaceSync(text);
          document.adoptedStyleSheets = document.adoptedStyleSheets.concat([sheet]);
        }
      } catch (e) { /* 忽略 */ }
    }
  }

  function swapPage(htmlText) {
    var doc;
    try { doc = new DOMParser().parseFromString(htmlText, 'text/html'); } catch (e) { return false; }
    var newMain = doc.querySelector('main#main');
    var curMain = document.querySelector('main#main');
    if (!newMain || !curMain) return false;
    document.title = doc.title;
    var nc = doc.querySelector('link[rel="canonical"]');
    var cc = document.querySelector('link[rel="canonical"]');
    if (nc && cc) cc.setAttribute('href', nc.getAttribute('href') || '');
    var nou = doc.querySelector('meta[property="og:url"]');
    var cou = document.querySelector('meta[property="og:url"]');
    if (nou && cou) cou.setAttribute('content', nou.getAttribute('content') || '');
    ensureTargetStyles(doc);
    curMain.className = newMain.className;
    curMain.innerHTML = newMain.innerHTML;
    // 页头常驻不重绘：同步主导航当前项（aria-current）
    var curNav = document.querySelectorAll('.mast-nav a');
    var want = {};
    var tn = doc.querySelectorAll('.mast-nav a[aria-current]');
    for (var i = 0; i < tn.length; i++) want[tn[i].getAttribute('href') || ''] = 1;
    for (var j = 0; j < curNav.length; j++) {
      var h = curNav[j].getAttribute('href') || '';
      if (want[h]) curNav[j].setAttribute('aria-current', 'page');
      else curNav[j].removeAttribute('aria-current');
    }
    initPage();
    return true;
  }

  function pjaxNavigate(u) {
    if (u.search) { location.href = u.href; return; }
    var seq = ++navSeq;
    if (loadingSeq) { loadingSeq = 0; html.classList.remove('pjax-loading'); }
    try { history.replaceState({ pjax: 1, scroll: window.scrollY || 0 }, ''); } catch (e) { /* 忽略 */ }
    var apply = function (text) {
      if (seq !== navSeq) return;
      endLoading(seq);
      if (!swapPage(text)) { location.href = u.href; return; }
      try { history.pushState({ pjax: 1, scroll: 0 }, '', u.pathname + u.search + u.hash); } catch (e2) { /* 忽略 */ }
      if (u.hash) {
        var targetId = u.hash.slice(1);
        try { targetId = decodeURIComponent(targetId); } catch (e3) { /* 忽略 */ }
        var el = document.getElementById(targetId);
        if (el) { el.scrollIntoView(); return; }
      }
      window.scrollTo(0, 0);
    };
    if (pageCache[u.pathname] !== undefined) { apply(pageCache[u.pathname]); return; }
    beginLoading(seq);
    fetchPage(u.pathname).then(apply, function () {
      if (seq !== navSeq) return;
      endLoading(seq);
      location.href = u.href;
    });
  }

  function onPjaxClick(e) {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    var a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
    if (!a) return;
    if (a.target && a.target !== '_self') return;
    if (a.hasAttribute('download')) return;
    var raw = a.getAttribute('href') || '';
    if (!raw || raw.charAt(0) === '#') return;
    var u;
    try { u = new URL(a.href, location.href); } catch (e2) { return; }
    if (u.origin !== location.origin) return;
    if (!pjaxUsable(u) || u.search) return;
    if (u.pathname === location.pathname) return;
    e.preventDefault();
    pjaxNavigate(u);
  }

  function onPjaxPop(e) {
    if (!pjaxActive) return;
    var st = e.state;
    if (!st || st.pjax !== 1) return;
    var seq = ++navSeq;
    if (loadingSeq) { loadingSeq = 0; html.classList.remove('pjax-loading'); }
    var key = location.pathname;
    var restore = st.scroll;
    var apply = function (text) {
      if (seq !== navSeq) return;
      endLoading(seq);
      if (!swapPage(text)) { location.reload(); return; }
      if (typeof restore === 'number') window.scrollTo(0, restore);
      else window.scrollTo(0, 0);
    };
    if (pageCache[key] !== undefined) apply(pageCache[key]);
    else {
      beginLoading(seq);
      fetchPage(key).then(apply, function () {
        if (seq !== navSeq) return;
        endLoading(seq);
        location.reload();
      });
    }
  }

  function initPjax() {
    if (!window.fetch || !window.Promise || !window.history || !window.DOMParser) return;
    try { if ('scrollRestoration' in history) history.scrollRestoration = 'manual'; } catch (e) { /* 忽略 */ }
    pjaxActive = true;
    try {
      if (!history.state || history.state.pjax !== 1) history.replaceState({ pjax: 1, scroll: 0 }, '');
    } catch (e2) { /* 忽略 */ }
    document.addEventListener('click', onPjaxClick);
    window.addEventListener('popstate', onPjaxPop);
    document.addEventListener('pointerover', function (e) {
      var a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
      if (a) prefetchFromAnchor(a);
    }, { passive: true });
    document.addEventListener('touchstart', function (e) {
      var a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
      if (a) prefetchFromAnchor(a);
    }, { passive: true });
    document.addEventListener('focusin', function (e) {
      var a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
      if (a) prefetchFromAnchor(a);
    });
  }

  /* ------------------------------------------------------------ 4. 页面初始化（初次 + 每次换页） */
  function initPage() {
    initPostFeatures();
    observeLinksForPrefetch();
  }

  /* ------------------------------------------------------------ 5. RUM：离开页面时上报一次 Navigation Timing */
  function initRum() {
    if (!html.hasAttribute('data-rum') || !window.performance || !performance.getEntriesByType) return;
    var nav = performance.getEntriesByType('navigation')[0];
    if (!nav) return;
    var fcpMs = null;
    try {
      var paints = performance.getEntriesByType('paint') || [];
      for (var pi = 0; pi < paints.length; pi++) {
        if (paints[pi].name === 'first-contentful-paint') fcpMs = paints[pi].startTime;
      }
    } catch (e) { /* 忽略 */ }
    if (fcpMs === null && 'PerformanceObserver' in window) {
      try {
        var po = new PerformanceObserver(function (list) {
          var es = list.getEntries();
          for (var ei = 0; ei < es.length; ei++) {
            if (es[ei].name === 'first-contentful-paint') fcpMs = es[ei].startTime;
          }
        });
        po.observe({ type: 'paint', buffered: true });
      } catch (e2) { /* 忽略 */ }
    }
    var sent = false;
    var navType = { navigate: 0, reload: 1, back_forward: 2, prerender: 3 }[nav.type];
    var rumReport = function () {
      if (sent || document.visibilityState === 'visible') return;
      sent = true;
      var p = { p: location.pathname.slice(0, 200) };
      if (typeof navType === 'number') p.t = navType;
      if (nav.responseStart > 0) p.ttfb = Math.max(0, Math.round(nav.responseStart));
      if (fcpMs !== null && fcpMs > 0) p.fcp = Math.round(fcpMs);
      if (nav.domContentLoadedEventEnd > 0) p.dcl = Math.round(nav.domContentLoadedEventEnd);
      if (nav.loadEventEnd > 0) p.load = Math.round(nav.loadEventEnd);
      var body = JSON.stringify(p);
      try {
        if (navigator.sendBeacon) {
          navigator.sendBeacon('/_rum', new Blob([body], { type: 'application/json' }));
        } else {
          fetch('/_rum', { method: 'POST', body: body, keepalive: true, headers: { 'Content-Type': 'application/json' } }).catch(function () {});
        }
      } catch (e3) { /* 忽略 */ }
    };
    document.addEventListener('visibilitychange', rumReport);
    window.addEventListener('pagehide', rumReport);
  }

  /* -------------------------------------------------------------- 总入口 */
  ready(function () {
    initThemeToggle();
    initPjax();
    initPage();
    initRum();
  });
})();
