(function () {
  "use strict";
  function legacyCopy(text) {
    var ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.top = "-1000px";
    document.body.appendChild(ta);
    ta.select();
    var ok = false;
    try {
      ok = document.execCommand("copy");
    } catch (e) {
      ok = false;
    }
    document.body.removeChild(ta);
    return ok;
  }
  document.addEventListener("click", function (ev) {
    var btn = ev.target && ev.target.closest ? ev.target.closest("[data-code-copy]") : null;
    if (!btn) return;
    var block = btn.closest(".code-block") || btn.parentElement;
    var code = block ? block.querySelector("pre code, pre") : null;
    if (!code) return;
    var text = code.innerText || code.textContent || "";
    var done = function (ok) {
      var old = btn.getAttribute("data-label") || btn.textContent || "复制";
      btn.setAttribute("data-label", old);
      btn.textContent = ok ? "已复制" : "复制失败";
      if (ok) btn.classList.add("copied");
      window.setTimeout(function () {
        btn.textContent = old;
        btn.classList.remove("copied");
      }, 1500);
    };
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(
        function () {
          done(true);
        },
        function () {
          done(legacyCopy(text));
        }
      );
    } else {
      done(legacyCopy(text));
    }
  });
})();
