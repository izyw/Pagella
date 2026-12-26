/* Paper 2 · interactions
 * 无依赖、无内联样式（CSP 合规）、DOM 批量操作包进 requestAnimationFrame。
 * 功能：三态外观菜单、移动端菜单、图片骨架、TOC 滚动高亮 + 抽屉、复制链接、标签排序、
 *       预取 + 客户端路由（PJAX：页面加载即预取链接，点击后局部换页，像 SPA 一样瞬时）、RUM。
 */
(function () {
  'use strict';

  var html = document.documentElement;
  var raf = window.requestAnimationFrame || function (fn) { return setTimeout(fn, 0); };

  function ready(fn) {
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', fn, { once: true });
    } else {
      fn();
    }
  }

  /* ------------------------------------------------------------ 外观切换 */
  var THEME_KEY = 'user-color-scheme';
  var THEME_COLORS = { dark: '#1a150f', light: '#f8f5f0' };

  function readTheme() {
    try {
      var v = localStorage.getItem(THEME_KEY);
      return v === 'dark' || v === 'light' ? v : 'auto';
    } catch (e) {
      return 'auto';
    }
  }

  function systemDark() {
    return window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches;
  }

  function syncThemeColor(mode) {
    var color = mode === 'dark' ? THEME_COLORS.dark
      : mode === 'light' ? THEME_COLORS.light
      : (systemDark() ? THEME_COLORS.dark : THEME_COLORS.light);
    var metas = document.querySelectorAll('meta[name="theme-color"]');
    for (var i = 0; i < metas.length; i++) metas[i].setAttribute('content', color);
  }

  function applyTheme(mode, persist) {
    raf(function () {
      html.classList.toggle('dark', mode === 'dark');
      html.classList.toggle('light', mode === 'light');
      syncThemeColor(mode);
      var menu = document.querySelector('.theme-menu');
      if (menu) {
        var items = menu.querySelectorAll('[role="menuitemradio"]');
        for (var i = 0; i < items.length; i++) {
          items[i].setAttribute('aria-checked', items[i].getAttribute('data-theme') === mode ? 'true' : 'false');
        }
      }
    });
    if (persist) {
      try {
        if (mode === 'auto') localStorage.removeItem(THEME_KEY);
        else localStorage.setItem(THEME_KEY, mode);
      } catch (e) { /* 隐私模式忽略 */ }
    }
  }

  /* ------------------------------------------------------------ 页头常驻交互（PJAX 不换页头） */
  function initHeader() {
    /* 1. 外观菜单 */
    var themeBtn = document.querySelector('[data-theme-toggle]');
    var themeMenu = document.querySelector('.theme-menu');
    if (themeBtn && themeMenu) {
      var closeTheme = function (focusBack) {
        if (themeMenu.hidden) return;
        themeMenu.hidden = true;
        themeBtn.setAttribute('aria-expanded', 'false');
        if (focusBack) themeBtn.focus();
      };
      // 菜单首次打开时，当前生效项先占据高亮（is-hot）；鼠标移入后交出高亮，
      // 由 :hover 接管：生效项首次打开时先保持高亮（is-hot），鼠标移入后交出高亮。
      var markHot = function () {
        var items = themeMenu.querySelectorAll('[role="menuitemradio"]');
        for (var i = 0; i < items.length; i++) items[i].classList.remove('is-hot');
        var cur = themeMenu.querySelector('[aria-checked="true"]');
        if (cur) cur.classList.add('is-hot');
      };
      var clearHot = function () {
        var hot = themeMenu.querySelector('.is-hot');
        if (hot) hot.classList.remove('is-hot');
      };
      themeMenu.addEventListener('mouseover', clearHot);
      themeMenu.addEventListener('mouseleave', clearHot);
      themeBtn.addEventListener('click', function (e) {
        e.stopPropagation();
        raf(function () {
          var open = themeMenu.hidden;
          themeMenu.hidden = !open;
          themeBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
          if (open) markHot(); else clearHot();
        });
      });
      themeMenu.addEventListener('click', function (e) {
        var item = e.target && e.target.closest ? e.target.closest('[role="menuitemradio"]') : null;
        if (!item) return;
        applyTheme(item.getAttribute('data-theme'), true);
        closeTheme(true);
      });
      document.addEventListener('click', function (e) {
        if (themeMenu.hidden) return;
        if (!themeMenu.contains(e.target) && e.target !== themeBtn) closeTheme(false);
      });
      document.addEventListener('keydown', function (e) {
        if (e.key === 'Escape') closeTheme(true);
      });
      applyTheme(readTheme(), false);
      if (window.matchMedia) {
        var mq = window.matchMedia('(prefers-color-scheme: dark)');
        var onMq = function () { if (readTheme() === 'auto') applyTheme('auto', false); };
        if (mq.addEventListener) mq.addEventListener('change', onMq);
        else if (mq.addListener) mq.addListener(onMq);
      }
    }

    /* 2. 移动端菜单 */
    var menuBtn = document.querySelector('[data-menu-toggle]');
    var mobileNav = document.querySelector('.mobile-nav');
    if (menuBtn && mobileNav) {
      var closeMobile = function () {
        if (mobileNav.hidden) return;
        mobileNav.hidden = true;
        mobileNav.classList.remove('is-open');
        menuBtn.setAttribute('aria-expanded', 'false');
      };
      menuBtn.addEventListener('click', function (e) {
        e.stopPropagation();
        raf(function () {
          var open = mobileNav.hidden;
          mobileNav.hidden = !open;
          mobileNav.classList.toggle('is-open', open);
          menuBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
        });
      });
      document.addEventListener('click', function (e) {
        if (mobileNav.hidden) return;
        if (!mobileNav.contains(e.target) && e.target !== menuBtn) closeMobile();
      });
      document.addEventListener('keydown', function (e) {
        if (e.key === 'Escape') closeMobile();
      });
      window.addEventListener('resize', closeMobile, { passive: true });
    }
  }

  /* ------------------------------------------------------------ 页面级功能（每次换页后重新绑定） */
  var pageCleanups = [];
  function addCleanup(fn) { pageCleanups.push(fn); }
  function runCleanups() {
    for (var i = 0; i < pageCleanups.length; i++) {
      try { pageCleanups[i](); } catch (e) { /* 忽略 */ }
    }
    pageCleanups = [];
  }

  /* 3. 图片骨架：加载并解码完成后撤掉占位灰底 */
  function finishImage(img, frame) {
    if (!(img.naturalWidth > 0)) { frame.classList.add('is-error'); return; }
    var done = function () { frame.classList.add('is-loaded'); };
    if (typeof img.decode === 'function') { img.decode().then(done, done); } else { done(); }
  }
  function markImage(img) {
    var frame = img.closest ? img.closest('.thumb, .post-cover') : null;
    if (!frame) return;
    if (img.complete) { finishImage(img, frame); return; }
    img.addEventListener('load', function () { finishImage(img, frame); }, { once: true });
    img.addEventListener('error', function () { frame.classList.add('is-error'); }, { once: true });
  }
  function initImages() {
    var imgs = document.querySelectorAll('.thumb img, .post-cover img');
    for (var i = 0; i < imgs.length; i++) markImage(imgs[i]);
  }

  /* 4. TOC 滚动高亮（侧栏目录 + 移动抽屉共用同一份 .toc-link）
   *    按滚动位置算出「当前读到的小节」——对锚点跳转/直接滚到底/短页面都稳定；
   *    高亮由 .toc-link.is-active 呈现（左侧强调色竖条覆盖在轨道线上）。 */
  function initToc() {
    var tocLinks = document.querySelectorAll('.toc-link');
    if (!tocLinks.length) return;
    var linkById = {};
    var heads = [];
    for (var j = 0; j < tocLinks.length; j++) {
      var href = tocLinks[j].getAttribute('href') || '';
      if (href.charAt(0) !== '#') continue;
      var id;
      try { id = decodeURIComponent(href.slice(1)); } catch (e) { id = href.slice(1); }
      var head = document.getElementById(id);
      if (!head) continue;
      if (!linkById[id]) { linkById[id] = []; heads.push(head); }
      linkById[id].push(tocLinks[j]);
    }
    if (!heads.length) return;
    var activeId = '';
    var setTocActive = function (id) {
      if (id === activeId) return;
      activeId = id;
      for (var k = 0; k < tocLinks.length; k++) {
        tocLinks[k].classList.remove('is-active');
        if (tocLinks[k].getAttribute('aria-current')) tocLinks[k].removeAttribute('aria-current');
      }
      var targets = linkById[id] || [];
      for (var k2 = 0; k2 < targets.length; k2++) {
        targets[k2].classList.add('is-active');
        targets[k2].setAttribute('aria-current', 'location');
      }
    };
    var computeTocActive = function () {
      var line = 96; // 吸顶页头 56px + 余量
      var cur = heads[0].id;
      for (var h = 0; h < heads.length; h++) {
        if (heads[h].getBoundingClientRect().top - line <= 0) cur = heads[h].id;
        else break;
      }
      setTocActive(cur);
    };
    var tocTicking = false;
    var onTocScroll = function () {
      if (tocTicking) return;
      tocTicking = true;
      raf(function () { tocTicking = false; computeTocActive(); });
    };
    window.addEventListener('scroll', onTocScroll, { passive: true });
    window.addEventListener('resize', onTocScroll, { passive: true });
    addCleanup(function () {
      window.removeEventListener('scroll', onTocScroll);
      window.removeEventListener('resize', onTocScroll);
    });
    setTocActive(heads[0].id);
    computeTocActive();
  }

  /* 5. 移动端目录抽屉 */
  function initTocDrawer() {
    var fab = document.querySelector('[data-toc-open]');
    var drawer = document.querySelector('.toc-drawer');
    if (!fab || !drawer) return;
    var closeDrawer = function (focusBack) {
      if (!drawer.classList.contains('is-open')) return;
      drawer.classList.remove('is-open');
      drawer.setAttribute('aria-hidden', 'true');
      html.classList.remove('toc-locked');
      if (focusBack) fab.focus();
    };
    fab.addEventListener('click', function () {
      raf(function () {
        drawer.classList.add('is-open');
        drawer.setAttribute('aria-hidden', 'false');
        html.classList.add('toc-locked');
      });
    });
    drawer.addEventListener('click', function (e) {
      if (e.target === drawer || (e.target.classList && (e.target.classList.contains('toc-backdrop') || e.target.classList.contains('toc-panel-close')))) closeDrawer(true);
      var a = e.target.closest ? e.target.closest('a[href^="#"]') : null;
      if (a) closeDrawer(false);
    });
    var onEsc = function (e) { if (e.key === 'Escape') closeDrawer(true); };
    document.addEventListener('keydown', onEsc);
    addCleanup(function () { document.removeEventListener('keydown', onEsc); });
  }

  /* 6. 复制链接 */
  function legacyCopy(text) {
    var ta = document.createElement('textarea');
    ta.value = text;
    ta.setAttribute('readonly', '');
    ta.className = 'sr-only';
    document.body.appendChild(ta);
    ta.select();
    try { document.execCommand('copy'); } catch (e) { /* ignore */ }
    document.body.removeChild(ta);
  }
  function initCopy() {
    var copyBtns = document.querySelectorAll('[data-copy-url]');
    for (var c = 0; c < copyBtns.length; c++) {
      (function (btn) {
        btn.addEventListener('click', function () {
          var url = btn.getAttribute('data-copy-url') || location.href;
          var done = function () {
            var label = btn.querySelector('.lc-copy-label');
            if (!label) return;
            var old = label.textContent;
            label.textContent = '已复制';
            setTimeout(function () { label.textContent = old; }, 2000);
          };
          if (navigator.clipboard && navigator.clipboard.writeText) {
            navigator.clipboard.writeText(url).then(done, function () { legacyCopy(url); done(); });
          } else {
            legacyCopy(url);
            done();
          }
        });
      })(copyBtns[c]);
    }
  }

  /* 7. 标签云排序（/tags/） */
  function initTagSort() {
    var sortBtns = document.querySelectorAll('[data-tag-sort]');
    var cloud = document.querySelector('.tag-cloud');
    if (!sortBtns.length || !cloud) return;
    var chips = Array.prototype.slice.call(cloud.children);
    var original = chips.slice();
    for (var s = 0; s < sortBtns.length; s++) {
      (function (btn) {
        btn.addEventListener('click', function () {
          var mode = btn.getAttribute('data-tag-sort');
          for (var b = 0; b < sortBtns.length; b++) sortBtns[b].setAttribute('aria-pressed', sortBtns[b] === btn ? 'true' : 'false');
          var sorted = original.slice();
          if (mode === 'name') {
            sorted.sort(function (x, y) {
              return (x.getAttribute('data-name') || '').localeCompare(y.getAttribute('data-name') || '', 'zh-Hans-CN');
            });
          } else {
            sorted.sort(function (x, y) {
              var d = (parseInt(y.getAttribute('data-count'), 10) || 0) - (parseInt(x.getAttribute('data-count'), 10) || 0);
              if (d !== 0) return d;
              return (x.getAttribute('data-name') || '').localeCompare(y.getAttribute('data-name') || '', 'zh-Hans-CN');
            });
          }
          raf(function () {
            var frag = document.createDocumentFragment();
            for (var q = 0; q < sorted.length; q++) frag.appendChild(sorted[q]);
            cloud.appendChild(frag);
          });
        });
      })(sortBtns[s]);
    }
  }

  /* ------------------------------------------------------------ PJAX：预取 + 客户端换页
   * 对齐参考站的「Next.js 预取 + 客户端路由」体验：
   *  - 页面加载后，视口附近（以及鼠标悬停/聚焦/触摸）的同源内链提前 fetch 成 HTML 文本放进内存缓存；
   *  - 点击站内链接时不再整页重载：从缓存取 HTML（没预热到的才现取），DOMParser 解析后只替换
   *    <main id="main"> / 侧栏 / 文章页的移动目录节点，同步 <title>，pushState 改地址栏，
   *    重新绑定页面级功能，滚动回顶（带 #hash 时定位到锚点）；
   *  - popstate 还原历史与滚动位置；取页失败（404/重定向/非 HTML）时退回浏览器整页导航。 */
  var pjaxActive = false;
  var pageCache = {};        // pathname -> html 文本
  var pageCacheOrder = [];
  var pagePending = {};      // pathname -> Promise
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
    // 页头常驻不重绘：同步顶栏主导航与移动菜单的当前项（aria-current），否则 PJAX 换页后高亮仍停在旧菜单
    var curNav = document.querySelectorAll('.mainnav a[href], .mobile-nav a[href]');
    var wantCur = {};
    var tn = doc.querySelectorAll('.mainnav a[aria-current], .mobile-nav a[aria-current]');
    for (var ni = 0; ni < tn.length; ni++) wantCur[tn[ni].getAttribute('href') || ''] = tn[ni].getAttribute('aria-current') || 'page';
    for (var nj = 0; nj < curNav.length; nj++) {
      var nh = curNav[nj].getAttribute('href') || '';
      if (wantCur[nh]) curNav[nj].setAttribute('aria-current', wantCur[nh]);
      else curNav[nj].removeAttribute('aria-current');
    }
    curMain.innerHTML = newMain.innerHTML;
    var curSide = document.querySelector('aside.sidebar');
    var newSide = doc.querySelector('aside.sidebar');
    if (newSide && curSide) curSide.innerHTML = newSide.innerHTML;
    else if (newSide && !curSide && curMain.parentNode) curMain.parentNode.appendChild(newSide);
    else if (!newSide && curSide && curSide.parentNode) curSide.parentNode.removeChild(curSide);
    var extras = ['.toc-fab-wrap', '.toc-drawer'];
    for (var i = 0; i < extras.length; i++) {
      var oldEl = document.querySelector(extras[i]);
      if (oldEl && oldEl.parentNode) oldEl.parentNode.removeChild(oldEl);
      var newEl = doc.querySelector(extras[i]);
      if (newEl) document.body.appendChild(document.importNode(newEl, true));
    }
    html.classList.remove('toc-locked');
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

  /* ------------------------------------------------------------ 页面初始化（初次 + 每次换页） */
  function initPage() {
    runCleanups();
    initImages();
    initToc();
    initTocDrawer();
    initCopy();
    initTagSort();
    observeLinksForPrefetch();
  }

  /* ------------------------------------------------------------ 8. RUM（仅整页导航上报一次） */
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
    initHeader();
    initPjax();
    initPage();
    initRum();
  });
})();
