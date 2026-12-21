/* Paper 2 · interactions
 * 无依赖、无内联样式（CCSP 合规）、全部 DOM 批量操作包进 requestAnimationFrame。
 * 功能：三态外观菜单、移动端菜单、图片骨架淡入、TOC 滚动高亮 + 抽屉、复制链接、标签排序。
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
  var THEME_COLORS = { dark: '#101012', light: '#fbfaf8' };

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
      } catch (e) { /* 私隐模式忽略 */ }
    }
  }

  /* -------------------------------------------------------------- 总入口 */
  ready(function () {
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
      // 由 :hover 接管 —— 与 Sukka 深色模式下拉菜单的 hovered/active 双状态一致。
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

    /* 3. 图片骨架：加载完成后淡入，去掉占位色 */
    function finishImage(img, frame) {
      if (!(img.naturalWidth > 0)) { frame.classList.add('is-error'); return; }
      // 解码完成后再撤掉骨架灰底（Sukka 的 useImageFullyLoaded 思路），避免淡出瞬间闪白
      var done = function () { frame.classList.add('is-loaded'); };
      if (typeof img.decode === 'function') { img.decode().then(done, done); } else { done(); }
    }
    function markImage(img) {
      var frame = img.closest ? img.closest('.thumb, .post-cover, .yg-thumb') : null;
      if (!frame) return;
      if (img.complete) { finishImage(img, frame); return; }
      img.addEventListener('load', function () { finishImage(img, frame); }, { once: true });
      img.addEventListener('error', function () { frame.classList.add('is-error'); }, { once: true });
    }
    var imgs = document.querySelectorAll('.thumb img, .post-cover img, .yg-thumb img');
    for (var i = 0; i < imgs.length; i++) markImage(imgs[i]);

    /* 4. TOC 滚动高亮（侧栏目录 + 移动抽屉共用同一份 .toc-link） */
    var tocLinks = document.querySelectorAll('.toc-link');
    if (tocLinks.length && 'IntersectionObserver' in window) {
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
      var activeId = '';
      var setActive = function (id) {
        if (id === activeId) return;
        activeId = id;
        raf(function () {
          for (var k = 0; k < tocLinks.length; k++) tocLinks[k].classList.remove('is-active');
          var targets = linkById[id] || [];
          for (var k2 = 0; k2 < targets.length; k2++) targets[k2].classList.add('is-active');
        });
      };
      if (heads.length) {
        var visible = {};
        var io = new IntersectionObserver(function (entries) {
          for (var e = 0; e < entries.length; e++) {
            var en = entries[e];
            if (en.isIntersecting) visible[en.target.id] = true;
            else delete visible[en.target.id];
          }
          var first = '';
          for (var h = 0; h < heads.length; h++) {
            if (visible[heads[h].id]) { first = heads[h].id; break; }
          }
          if (first) setActive(first);
        }, { rootMargin: '-76px 0px -65% 0px', threshold: 0 });
        for (var m = 0; m < heads.length; m++) io.observe(heads[m]);
        setActive(heads[0].id);
      }
    }

    /* 5. 移动端目录抽屉 */
    var fab = document.querySelector('[data-toc-open]');
    var drawer = document.querySelector('.toc-drawer');
    if (fab && drawer) {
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
      document.addEventListener('keydown', function (e) {
        if (e.key === 'Escape') closeDrawer(true);
      });
    }

    /* 6. 复制链接 */
    var copyBtns = document.querySelectorAll('[data-copy-url]');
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

    /* 8. RUM：pagehide / 切到后台时用 sendBeacon 上报一次 Navigation Timing 分阶段耗时
     *    （Sukka「我的博客有多快」的观测思路：TTFB / FCP / DCL / Load）。
     *    只发 pathname 与毫秒数，无 Cookie、无标识；<html data-rum> 由主题设置控制。 */
    if (html.hasAttribute('data-rum') && window.performance && performance.getEntriesByType) {
      var nav = performance.getEntriesByType('navigation')[0];
      if (nav) {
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
    }

    /* 7. 标签云排序（/tags/） */
    var sortBtns = document.querySelectorAll('[data-tag-sort]');
    var cloud = document.querySelector('.tag-cloud');
    if (sortBtns.length && cloud) {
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
  });
})();
