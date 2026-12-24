/* Pagella 后台脚本 · 0.9.6
   零依赖、零外部请求；所有交互都由页面上的 data-* 钩子触发，缺元素即自动跳过。 */
(function () {
  "use strict";

  var $ = function (sel, root) {
    return (root || document).querySelector(sel);
  };
  var $$ = function (sel, root) {
    return Array.prototype.slice.call((root || document).querySelectorAll(sel));
  };

  /* ---------- 0. 顶栏：三态主题切换（自动 / 亮 / 暗，存 pagella.theme）与账户菜单 ---------- */

  (function () {
    var b = $(".theme-toggle");
    if (b) {
      var root = document.documentElement;
      var modes = ["auto", "light", "dark"];
      var labels = { auto: "自动", light: "亮", dark: "暗" };
      var cur = "auto";
      try {
        cur = localStorage.getItem("pagella.theme") || "auto";
      } catch (err) {
        /* 隐私模式等场景按自动处理 */
      }
      if (modes.indexOf(cur) < 0) cur = "auto";
      var apply = function () {
        if (cur === "auto") root.removeAttribute("data-theme");
        else root.setAttribute("data-theme", cur);
        b.setAttribute("data-mode", cur);
        b.setAttribute("aria-label", "主题：" + labels[cur] + "（点击切换）");
      };
      b.addEventListener("click", function () {
        cur = modes[(modes.indexOf(cur) + 1) % 3];
        try {
          if (cur === "auto") localStorage.removeItem("pagella.theme");
          else localStorage.setItem("pagella.theme", cur);
        } catch (err) {
          /* ignore */
        }
        apply();
      });
      apply();
    }
    var menu = $("details.usermenu");
    if (menu) {
      document.addEventListener("click", function (e) {
        if (menu.open && !menu.contains(e.target)) menu.open = false;
      });
      document.addEventListener("keydown", function (e) {
        if (e.key === "Escape" && menu.open) menu.open = false;
      });
    }
  })();

  /* ---------- 1. data-confirm：提交前二次确认 ---------- */

  document.addEventListener(
    "submit",
    function (e) {
      var form = e.target;
      if (!(form instanceof HTMLFormElement)) return;
      var btn = e.submitter || null;
      var msg = (btn && btn.getAttribute("data-confirm")) || form.getAttribute("data-confirm");
      // 批量操作表单由批量脚本在“已勾选 + 已选动作”校验后再确认，避免先确认后报错
      if (msg && !form.hasAttribute("data-batch")) {
        if (!window.confirm(msg)) {
          e.preventDefault();
          e.stopImmediatePropagation();
          return;
        }
      }
      // 提交已放行（保存文章/页面等）：清除本地草稿与“未保存修改”标记，
      // 否则保存后的跳转（?m=saved）仍被 beforeunload 拦成浏览器的“离开此网站？”弹窗。
      var key = form.getAttribute("data-draft-key");
      if (key) {
        try {
          localStorage.removeItem(key);
        } catch (err) {
          /* 隐私模式等场景忽略 */
        }
      }
      if (form === editForm || key) dirty = false;
    },
    true
  );

  /* ---------- 2. data-copy：复制文本 ---------- */

  function copyText(text) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      return navigator.clipboard.writeText(text).catch(function () {
        return legacyCopy(text);
      });
    }
    return legacyCopy(text);
  }

  function legacyCopy(text) {
    return new Promise(function (resolve, reject) {
      var ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.left = "-9999px";
      document.body.appendChild(ta);
      ta.select();
      try {
        if (document.execCommand("copy")) resolve();
        else reject(new Error("copy failed"));
      } catch (err) {
        reject(err);
      } finally {
        ta.remove();
      }
    });
  }

  document.addEventListener("click", function (e) {
    var el = e.target.closest ? e.target.closest("[data-copy]") : null;
    if (!el) return;
    e.preventDefault();
    var text = el.getAttribute("data-copy") || "";
    var old = el.textContent;
    copyText(text).then(
      function () {
        el.textContent = "已复制";
        setTimeout(function () {
          el.textContent = old;
        }, 1200);
      },
      function () {
        el.textContent = "复制失败";
        setTimeout(function () {
          el.textContent = old;
        }, 1500);
      }
    );
  });

  /* ---------- 3. 文章编辑器：工具栏 / 防抖预览 / 字数 / 本地草稿 ---------- */

  var editor = $("#editor");
  var editForm = $("#edit-form");
  var preview = $("#preview");
  var wordCount = $("#word-count");
  var draftStatus = $("#draft-status");
  var dirty = false; // 是否有未保存修改（离开前提示）

  function csrfToken() {
    var input = (editForm || document).querySelector("input[name='csrf_token']");
    return input ? input.value : "";
  }

  function runPreview() {
    if (!editor || !preview) return;
    var text = editor.value;
    if (!text.trim()) {
      preview.innerHTML = "";
      preview.classList.remove("is-error");
      return;
    }
    var body = new URLSearchParams();
    body.set("csrf_token", csrfToken());
    body.set("text", text);
    fetch("/admin/preview", {
      method: "POST",
      credentials: "same-origin",
      headers: {
        "Content-Type": "application/x-www-form-urlencoded;charset=UTF-8",
        "X-Requested-With": "fetch",
      },
      body: body.toString(),
    })
      .then(function (r) {
        if (!r.ok) throw new Error("HTTP " + r.status);
        return r.text();
      })
      .then(function (html) {
        preview.innerHTML = html;
        preview.classList.remove("is-error");
      })
      .catch(function (err) {
        preview.classList.add("is-error");
        preview.textContent = "预览暂时不可用：" + err.message;
      });
  }

  var previewTimer = 0;
  function schedulePreview(immediate) {
    if (!editor || !preview) return;
    clearTimeout(previewTimer);
    if (immediate) {
      runPreview();
    } else {
      previewTimer = setTimeout(runPreview, 300);
    }
  }

  function updateWordCount() {
    if (!editor || !wordCount) return;
    var text = editor.value;
    var chars = text.replace(/\s+/g, "").length;
    var lines = text ? text.split("\n").length : 0;
    var minutes = Math.max(1, Math.ceil(chars / 400));
    wordCount.textContent = chars ? chars + " 字 · " + lines + " 行 · 约 " + minutes + " 分钟" : "";
  }

  // ---- 本地草稿 ----
  var draftKey = editForm ? editForm.getAttribute("data-draft-key") : "";
  var draftTimer = 0;

  function draftFields() {
    var titleEl = editForm ? editForm.querySelector(".title-input") : null;
    return {
      title: titleEl ? titleEl.value : "",
      text: editor ? editor.value : "",
    };
  }

  function saveDraft() {
    if (!draftKey || !editForm) return;
    var f = draftFields();
    try {
      if (!f.title.trim() && !editor.value.trim()) {
        localStorage.removeItem(draftKey);
      } else {
        localStorage.setItem(
          draftKey,
          JSON.stringify({ title: f.title, text: f.text, ts: Date.now() })
        );
      }
      if (draftStatus) {
        var d = new Date();
        var pad = function (n) {
          return n < 10 ? "0" + n : "" + n;
        };
        draftStatus.textContent =
          "草稿已存本地 " + pad(d.getHours()) + ":" + pad(d.getMinutes()) + ":" + pad(d.getSeconds());
      }
    } catch (err) {
      /* localStorage 不可用时静默跳过 */
    }
  }

  function scheduleDraft() {
    if (!draftKey) return;
    clearTimeout(draftTimer);
    draftTimer = setTimeout(saveDraft, 1200);
  }

  function readDraft() {
    if (!draftKey) return null;
    try {
      var raw = localStorage.getItem(draftKey);
      if (!raw) return null;
      var d = JSON.parse(raw);
      if (!d || typeof d.text !== "string") return null;
      return d;
    } catch (err) {
      return null;
    }
  }

  function restoreDraft(d) {
    var titleEl = editForm ? editForm.querySelector(".title-input") : null;
    if (titleEl && typeof d.title === "string" && d.title.trim()) titleEl.value = d.title;
    if (editor) editor.value = d.text;
    updateWordCount();
    schedulePreview(true);
    dirty = true;
    if (draftStatus) draftStatus.textContent = "已恢复本地草稿";
  }

  function showDraftPrompt(d) {
    if (!draftStatus) return;
    var when = new Date(d.ts || Date.now());
    var pad = function (n) {
      return n < 10 ? "0" + n : "" + n;
    };
    var label = when.getMonth() + 1 + "/" + when.getDate() + " " + pad(when.getHours()) + ":" + pad(when.getMinutes());
    draftStatus.textContent = "发现本地草稿（" + label + "）：";
    var b1 = document.createElement("button");
    b1.type = "button";
    b1.className = "link";
    b1.textContent = "恢复";
    b1.addEventListener("click", function () {
      restoreDraft(d);
    });
    var b2 = document.createElement("button");
    b2.type = "button";
    b2.className = "link danger";
    b2.textContent = "丢弃";
    b2.addEventListener("click", function () {
      try {
        localStorage.removeItem(draftKey);
      } catch (err) {
        /* ignore */
      }
      draftStatus.textContent = "";
    });
    draftStatus.appendChild(b1);
    draftStatus.appendChild(document.createTextNode(" · "));
    draftStatus.appendChild(b2);
  }

  function insertAtCaret(before, after) {
    if (!editor) return;
    var start = editor.selectionStart;
    var end = editor.selectionEnd;
    var val = editor.value;
    var selected = val.slice(start, end);
    var insert;

    // 行首前缀类（标题、引用、列表）：多行时逐行加前缀
    var linePrefix = before.indexOf("\n") === 0 && after === "\n" && selected.indexOf("\n") !== -1;
    if (linePrefix) {
      var prefix = before.slice(1);
      insert = before + selected.split("\n").map(function (line) { return prefix + line; }).join("\n") + after;
    } else {
      insert = before + selected + after;
    }

    editor.value = val.slice(0, start) + insert + val.slice(end);
    var caret = start + before.length + selected.length;
    // 链接类把光标放进行内文字
    if (before === "[" && after === "](https://)" && !selected) caret = start + 1;
    editor.focus();
    editor.setSelectionRange(caret, caret);
    editor.dispatchEvent(new Event("input", { bubbles: true }));
  }

  function uploadImageAndInsert() {
    if (!editor || !editForm) return;
    var fileInput = document.createElement("input");
    fileInput.type = "file";
    fileInput.accept = "image/jpeg,image/png,image/webp,image/gif,image/svg+xml";
    fileInput.addEventListener("change", function () {
      var file = fileInput.files && fileInput.files[0];
      if (!file) return;
      if (draftStatus) draftStatus.textContent = "正在上传图片……";
      var fd = new FormData();
      fd.set("csrf_token", csrfToken());
      fd.set("file", file, file.name);
      fetch("/admin/media/upload?ajax=1", {
        method: "POST",
        credentials: "same-origin",
        body: fd,
      })
        .then(function (r) {
          return r.json().catch(function () {
            return { ok: false, error: "HTTP " + r.status };
          });
        })
        .then(function (data) {
          if (data && data.ok) {
            insertAtCaret(data.markdown || "![](" + data.url + ")", "");
            if (draftStatus) draftStatus.textContent = "图片已插入";
          } else {
            var msg = (data && data.error) || "上传失败";
            if (draftStatus) draftStatus.textContent = "上传失败：" + msg;
            else window.alert("上传失败：" + msg);
          }
        })
        .catch(function (err) {
          if (draftStatus) draftStatus.textContent = "上传失败：" + err.message;
        });
    });
    fileInput.click();
  }

  if (editor) {
    $$(".tool-btn[data-md]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        var act = btn.getAttribute("data-md");
        if (act === "image") {
          uploadImageAndInsert();
          return;
        }
        if (act === "preview") {
          schedulePreview(true);
          return;
        }
        insertAtCaret(btn.getAttribute("data-before") || "", btn.getAttribute("data-after") || "");
      });
    });

    editor.addEventListener("input", function () {
      dirty = true;
      updateWordCount();
      schedulePreview(false);
      scheduleDraft();
    });

    // Tab 插入两个空格而不是跳走焦点
    editor.addEventListener("keydown", function (e) {
      if (e.key !== "Tab" || e.shiftKey || e.ctrlKey || e.metaKey || e.altKey) return;
      e.preventDefault();
      insertAtCaret("  ", "");
    });

    // Ctrl/Cmd + S 保存
    document.addEventListener("keydown", function (e) {
      if ((e.ctrlKey || e.metaKey) && (e.key === "s" || e.key === "S")) {
        var form = editForm || $(".file-main form");
        if (form) {
          e.preventDefault();
          if (typeof form.requestSubmit === "function") form.requestSubmit();
          else form.submit();
        }
      }
    });

    if (editForm) {
      var titleEl = editForm.querySelector(".title-input");
      if (titleEl) {
        titleEl.addEventListener("input", function () {
          dirty = true;
          scheduleDraft();
        });
      }
      var saved = readDraft();
      if (saved) {
        var cur = draftFields();
        if (saved.text !== cur.text || (saved.title || "") !== cur.title) {
          showDraftPrompt(saved);
        }
      }
    }

    updateWordCount();
    schedulePreview(true);

    window.addEventListener("beforeunload", function (e) {
      if (!dirty) return;
      e.preventDefault();
      e.returnValue = "";
    });
  }

  /* ---------- 3.5 自定义字段行：添加 / 删除（无需服务端往返） ---------- */

  var fieldRows = $("#field-rows");
  if (fieldRows) {
    var nextFieldIdx = 0;
    Array.prototype.forEach.call(fieldRows.querySelectorAll("input[name^='fkey_']"), function (el) {
      var m = /^fkey_(\d+)$/.exec(el.name || "");
      if (m) nextFieldIdx = Math.max(nextFieldIdx, parseInt(m[1], 10) + 1);
    });
    var addFieldBtn = $("[data-add-field]");
    if (addFieldBtn) {
      addFieldBtn.addEventListener("click", function () {
        var i = nextFieldIdx++;
        var row = document.createElement("div");
        row.className = "field-row";
        var k = document.createElement("input");
        k.name = "fkey_" + i;
        k.placeholder = "名称";
        k.maxLength = 64;
        k.setAttribute("aria-label", "字段名");
        var v = document.createElement("input");
        v.name = "fval_" + i;
        v.placeholder = "值";
        v.setAttribute("aria-label", "字段值");
        var del = document.createElement("button");
        del.type = "button";
        del.className = "btn ghost btn--sm";
        del.setAttribute("data-del-field", "");
        del.title = "删除此字段";
        del.textContent = "×";
        row.appendChild(k);
        row.appendChild(v);
        row.appendChild(del);
        fieldRows.appendChild(row);
        k.focus();
      });
    }
    fieldRows.addEventListener("click", function (e) {
      var btn = e.target && e.target.closest ? e.target.closest("[data-del-field]") : null;
      if (!btn || !fieldRows.contains(btn)) return;
      var row = btn.closest(".field-row");
      if (!row) return;
      // 至少留一行空白行，方便继续填写
      if (fieldRows.querySelectorAll(".field-row").length <= 1) {
        Array.prototype.forEach.call(row.querySelectorAll("input"), function (inp) {
          inp.value = "";
        });
        return;
      }
      row.parentNode.removeChild(row);
    });
  }

  /* ---------- 3.6 页头导航：下拉添加链接行 / 删除行（外观 → 导航与小工具） ---------- */

  var navRows = $("#nav-rows");
  if (navRows) {
    var nextNav = parseInt(navRows.getAttribute("data-next") || "0", 10) || 0;
    var navSel = $("[data-add-nav]");
    var navAddBtn = $("[data-add-nav-btn]");
    var addNavRow = function (label, url) {
      var i = nextNav++;
      var row = document.createElement("div");
      row.className = "nav-row";
      var a = document.createElement("input");
      a.name = "ml_" + i;
      a.value = label || "";
      a.placeholder = "显示文字";
      a.maxLength = 60;
      a.setAttribute("aria-label", "链接文字");
      var b = document.createElement("input");
      b.name = "mu_" + i;
      b.value = url || "";
      b.placeholder = "/path/ 或 https://…";
      b.maxLength = 500;
      b.setAttribute("aria-label", "链接地址");
      var del = document.createElement("button");
      del.type = "button";
      del.className = "btn ghost btn--sm";
      del.setAttribute("data-del-nav", "");
      del.title = "删除这一项";
      del.setAttribute("aria-label", "删除这一项");
      del.textContent = "×";
      row.appendChild(a);
      row.appendChild(b);
      row.appendChild(del);
      navRows.appendChild(row);
      a.focus();
    };
    if (navSel && navAddBtn) {
      navAddBtn.addEventListener("click", function () {
        var opt = navSel.options[navSel.selectedIndex];
        if (!opt || !opt.value) return;
        addNavRow(opt.getAttribute("data-label") || "", opt.getAttribute("data-url") || "");
        navSel.value = "";
      });
    }
    navRows.addEventListener("click", function (e) {
      var btn = e.target && e.target.closest ? e.target.closest("[data-del-nav]") : null;
      if (!btn || !navRows.contains(btn)) return;
      var row = btn.closest(".nav-row");
      if (row) row.parentNode.removeChild(row);
    });
  }

  /* ---------- 4. 登录页等：聚焦首个空输入框（服务端已有 autofocus，这里兜底） ---------- */

  var authCard = $(".auth-card");
  if (authCard) {
    var first = authCard.querySelector("input:not([type='hidden']):not([disabled])");
    if (first && document.activeElement !== first) {
      try {
        first.focus();
      } catch (err) {
        /* ignore */
      }
    }
  }

  /* 主题设置 · 多选可拖拽排序（theme.toml type="order"）：勾选即同步隐藏域，拖动「⋮⋮」调顺序 */
  (function () {
    var lists = document.querySelectorAll('[data-order-list]');
    if (!lists.length) return;
  function sync(list) {
    var input = list.querySelector('[data-order-input]');
    if (!input) return;
    var vals = [];
    var items = list.querySelectorAll('.order-item');
    for (var i = 0; i < items.length; i++) {
      var cb = items[i].querySelector('input[type=checkbox]');
      if (cb && cb.checked) vals.push(items[i].getAttribute('data-val') || '');
    }
    input.value = vals.join(',');
  }
  for (var li = 0; li < lists.length; li++) {
    (function (list) {
      list.addEventListener('change', function () { sync(list); });
      var dragEl = null;
      list.addEventListener('dragstart', function (e) {
        var it = e.target && e.target.closest ? e.target.closest('.order-item') : null;
        if (!it) return;
        dragEl = it;
        it.classList.add('is-dragging');
        try {
          e.dataTransfer.effectAllowed = 'move';
          e.dataTransfer.setData('text/plain', it.getAttribute('data-val') || '');
        } catch (err) { /* 忽略 */ }
      });
      list.addEventListener('dragover', function (e) {
        if (!dragEl) return;
        e.preventDefault();
        try { e.dataTransfer.dropEffect = 'move'; } catch (err) { /* 忽略 */ }
        var after = null;
        var items = list.querySelectorAll('.order-item:not(.is-dragging)');
        for (var i = 0; i < items.length; i++) {
          var r = items[i].getBoundingClientRect();
          if (e.clientY < r.top + r.height / 2) { after = items[i]; break; }
        }
        if (after) list.insertBefore(dragEl, after); else list.appendChild(dragEl);
      });
      list.addEventListener('drop', function (e) { e.preventDefault(); });
      list.addEventListener('dragend', function () {
        if (dragEl) dragEl.classList.remove('is-dragging');
        dragEl = null;
        sync(list);
      });
    })(lists[li]);
  }
  })();

  /* ---------- N. 批量操作：全选 / 计数 / 提交校验 ---------- */

  (function () {
    var forms = $$("form[data-batch]");
    if (!forms.length) return;
    var boxesOf = function (formId) {
      return $$('input[type="checkbox"][name="ids"][form="' + formId + '"]');
    };
    var sync = function (form) {
      var formId = form.id;
      var boxes = boxesOf(formId);
      var n = 0;
      boxes.forEach(function (b) {
        if (b.checked) n++;
        var row = b.closest ? b.closest("tr, .cm-item, .media-item, .media-row") : null;
        if (row) row.classList.toggle("is-selected", !!b.checked);
      });
      $$('input[data-batch-all="' + formId + '"]').forEach(function (a) {
        a.checked = boxes.length > 0 && n === boxes.length;
        a.indeterminate = n > 0 && n < boxes.length;
      });
      var info = form.querySelector("[data-batch-count]");
      if (info) {
        var idle = info.getAttribute("data-batch-idle") || "已选 0 项";
        info.textContent = n > 0 ? "已选 " + n + " 项" : idle;
        info.classList.toggle("is-active", n > 0);
      }
      var sub = form.querySelector("[data-batch-submit]");
      if (sub) sub.disabled = n === 0;
      var clear = form.querySelector("[data-batch-clear]");
      if (clear) clear.hidden = n === 0;
      form.classList.toggle("is-active", n > 0);
    };
    forms.forEach(sync);
    document.addEventListener("change", function (e) {
      var t = e.target;
      if (!(t instanceof HTMLInputElement) || t.type !== "checkbox") return;
      var fid = t.getAttribute("data-batch-all");
      if (fid) {
        var on = t.checked;
        boxesOf(fid).forEach(function (b) {
          b.checked = on;
        });
        var f = document.getElementById(fid);
        if (f) sync(f);
        return;
      }
      if (t.name === "ids") {
        var form = t.form || document.getElementById(t.getAttribute("form") || "");
        if (form && form.hasAttribute("data-batch")) sync(form);
      }
    });
    document.addEventListener("click", function (e) {
      var clear = e.target && e.target.closest ? e.target.closest("[data-batch-clear]") : null;
      if (!clear) return;
      var form = clear.closest("form[data-batch]");
      if (!form) return;
      boxesOf(form.id).forEach(function (b) {
        b.checked = false;
      });
      sync(form);
    });
    document.addEventListener(
      "submit",
      function (e) {
        var f = e.target;
        if (!(f instanceof HTMLFormElement) || !f.hasAttribute("data-batch")) return;
        var boxes = boxesOf(f.id);
        var n = 0;
        boxes.forEach(function (b) {
          if (b.checked) n++;
        });
        var sel = f.querySelector('select[name="action"]');
        if (!n) {
          e.preventDefault();
          e.stopImmediatePropagation();
          window.alert("请先勾选要操作的项目。");
          return;
        }
        if (sel && !sel.value) {
          e.preventDefault();
          e.stopImmediatePropagation();
          window.alert("请先选择要执行的批量操作。");
          sel.focus();
          return;
        }
        var btn = e.submitter || null;
        var msg = (btn && btn.getAttribute("data-confirm")) || f.getAttribute("data-confirm");
        if (msg && !window.confirm(msg)) {
          e.preventDefault();
          e.stopImmediatePropagation();
        }
      },
      true
    );
  })();

  /* ---------- N.5 媒体库列表：展开 / 收起行内元数据表单 ---------- */

  (function () {
    document.addEventListener("click", function (e) {
      var btn = e.target && e.target.closest ? e.target.closest("[data-media-meta]") : null;
      if (!btn) return;
      var id = btn.getAttribute("data-media-meta");
      var row = document.getElementById("media-meta-" + id);
      if (!row) return;
      var open = row.hasAttribute("hidden");
      if (open) row.removeAttribute("hidden");
      else row.setAttribute("hidden", "");
      btn.setAttribute("aria-expanded", open ? "true" : "false");
      btn.textContent = open ? "收起元数据" : "编辑元数据";
    });
  })();

  /* ---------- N+1. 下拉筛选自动提交（每页条数等 data-auto-submit） ---------- */

  document.addEventListener("change", function (e) {
    var t = e.target;
    if (!(t instanceof HTMLSelectElement) || !t.hasAttribute("data-auto-submit") || !t.form) return;
    if (typeof t.form.requestSubmit === "function") t.form.requestSubmit();
    else t.form.submit();
  });
})();
