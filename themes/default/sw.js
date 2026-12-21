/* Pagella 默认主题 Service Worker：
 * 回访秒开——同源页面与静态资源先返回本地副本，同时后台用网络刷新副本供下次使用；
 * 不接管后台、API、评论、搜索、Feed、健康检查、媒体与 Range 请求。 */
"use strict";
var CACHE = "pagella-shell-v2";
var MAX_ENTRIES = 120;

function bypass(p) {
  if (p === "/sw.js" || p === "/healthz" || p === "/sitemap.xml" || p === "/robots.txt") return true;
  if (p === "/admin" || p === "/search" || p === "/search/" || p === "/feed" || p === "/feed/" || p === "/atom" || p === "/atom/") return true;
  var prefixes = ["/admin/", "/api/", "/comment/", "/feed/", "/atom/", "/search/", "/media/", "/assets/admin/"];
  for (var i = 0; i < prefixes.length; i++) {
    if (p.indexOf(prefixes[i]) === 0) return true;
  }
  return false;
}

function trim(cache) {
  return cache.keys().then(function (keys) {
    if (keys.length <= MAX_ENTRIES) return;
    var drop = keys.slice(0, keys.length - MAX_ENTRIES);
    return Promise.all(drop.map(function (k) { return cache.delete(k); }));
  });
}

self.addEventListener("install", function () {
  self.skipWaiting();
});

self.addEventListener("activate", function (event) {
  event.waitUntil(
    caches.keys().then(function (keys) {
      return Promise.all(keys.map(function (k) {
        return k.indexOf("pagella-") === 0 && k !== CACHE ? caches.delete(k) : null;
      }));
    }).then(function () { return self.clients.claim(); })
  );
});

self.addEventListener("fetch", function (event) {
  var req = event.request;
  if (req.method !== "GET") return;
  // PJAX 的预取/换页 fetch 直接走网络（配合内存缓存），不经过 SW 的离线壳
  if (req.headers.get("X-Requested-With") === "pjax") return;
  var url;
  try { url = new URL(req.url); } catch (e) { return; }
  if (url.origin !== self.location.origin || bypass(url.pathname)) return;
  if (req.headers.has("range")) return;
  var cacheP = caches.open(CACHE);
  // 后台刷新：真实请求照发，成功的同源 200 响应写回本地副本；失败静默。
  var netP = cacheP.then(function (cache) {
    return fetch(req).then(function (res) {
      if (res && res.status === 200 && res.type === "basic" && !res.redirected) {
        return cache.put(req, res.clone()).then(function () { return trim(cache); }).then(function () { return res; });
      }
      return res;
    });
  });
  event.waitUntil(netP.catch(function () {}));
  event.respondWith(
    cacheP.then(function (cache) {
      return cache.match(req, { ignoreVary: true });
    }).then(function (hit) {
      return hit || netP;
    })
  );
});
