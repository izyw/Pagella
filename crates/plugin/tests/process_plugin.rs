//! 进程插件运行时集成测试：用本机 Python 3 实跑 `examples/plugin-demo/plugin.py` 的同类协议，
//! 覆盖 filter 链、action + kv 写回、admin.page 载荷、超时杀进程与不可执行原因。
//! 本机没有 python/python3 时自动跳过（打印说明）。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use pagella_plugin::manifest::PluginManifest;
use pagella_plugin::process;
use pagella_plugin_sdk::{BoxFut, HostApi, NativePlugin};

struct StubHost {
    kv: Mutex<HashMap<String, String>>,
    logs: Mutex<Vec<(String, String)>>,
    settings: Vec<(String, String)>,
    caps: HashSet<String>,
}

impl HostApi for StubHost {
    fn kv_get<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<Option<String>, String>> {
        Box::pin(async move { Ok(self.kv.lock().unwrap().get(key).cloned()) })
    }
    fn kv_set<'a>(&'a self, key: &'a str, value: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.kv.lock().unwrap().insert(key.to_string(), value.to_string());
            Ok(())
        })
    }
    fn kv_incr<'a>(&'a self, key: &'a str, delta: i64) -> BoxFut<'a, Result<i64, String>> {
        Box::pin(async move {
            let mut g = self.kv.lock().unwrap();
            let cur = g.get(key).and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
            let next = cur + delta;
            g.insert(key.to_string(), next.to_string());
            Ok(next)
        })
    }
    fn kv_delete<'a>(&'a self, key: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.kv.lock().unwrap().remove(key);
            Ok(())
        })
    }
    fn kv_list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFut<'a, Result<Vec<(String, String)>, String>> {
        Box::pin(async move {
            let map = self.kv.lock().unwrap();
            Ok(map
                .iter()
                .filter(|(k, _)| k.starts_with(prefix))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect())
        })
    }
    fn log(&self, level: &str, msg: &str) {
        self.logs.lock().unwrap().push((level.to_string(), msg.to_string()));
    }
    fn setting(&self, key: &str) -> Option<String> {
        self.settings
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }
    fn settings_all(&self) -> Vec<(String, String)> {
        self.settings.clone()
    }
    fn http_get<'a>(&'a self, _url: &'a str) -> BoxFut<'a, Result<String, String>> {
        Box::pin(async { Err("stub: http 未实现".to_string()) })
    }
    fn http_post<'a>(
        &'a self,
        _url: &'a str,
        _body: &'a str,
    ) -> BoxFut<'a, Result<String, String>> {
        Box::pin(async { Err("stub: http 未实现".to_string()) })
    }
    fn mail_send<'a>(
        &'a self,
        _to: &'a str,
        _subject: &'a str,
        _body: &'a str,
    ) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async { Err("stub: mail 未实现".to_string()) })
    }
    fn site_info(&self) -> String {
        r#"{"site_name":"测试站","site_url":"http://example.test","admin_mail":"","version":"test","theme":"default"}"#.to_string()
    }
    fn has_cap(&self, cap: &str) -> bool {
        self.caps.contains(cap)
    }
}

const PY_SRC: &str = r#"
import json, sys, time, os

def main():
    req = json.load(sys.stdin)
    hook = req.get("hook", "")
    data = req.get("input")
    if hook == "filter.content":
        html = (data or {}).get("html", "") if isinstance(data, dict) else str(data)
        note = (req.get("settings") or {}).get("note", "")
        print(json.dumps({"output": {"html": html + "<!--" + note + "-->"}}))
    elif hook == "action.post.view":
        pid = (data or {}).get("id")
        kv = req.get("kv") or {}
        prev = int(kv.get(f"views:{pid}", "0"))
        print(json.dumps({"kv_set": {f"views:{pid}": str(prev + 1)}, "log": [{"level": "info", "message": "view"}]}))
    elif hook == "admin.page":
        print(json.dumps({"output": {"status": 200, "content-type": "text/html; charset=utf-8", "body": "<p>note=" + (req.get("settings") or {}).get("note", "") + "</p>"}}))
    elif hook == "filter.excerpt":
        # 响应里的 kv_incr：宿主原子自增（不需要 kv 快照）
        print(json.dumps({"kv_incr": {"oneshot-inc": 3}}))
    elif hook == "action.slow":
        time.sleep(5)
        print("{}")
    else:
        print("{}")

main()
"#;

fn python_available() -> bool {
    process::find_in_path("python").is_some() || process::find_in_path("python3").is_some()
}

fn setup(src: &str) -> (PathBuf, std::sync::Arc<dyn NativePlugin>, StubHost) {
    let dir = std::env::temp_dir().join(format!(
        "pagella-plugin-test-{}-{}",
        std::process::id(),
        pagella_core::util::random_hex(4)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plugin.py"), src).unwrap();
    let manifest = PluginManifest::parse(
        "id = \"probe\"\napi = 1\nentry = \"plugin.py\"\nhooks = [\"filter.content\", \"action.post.view\", \"admin.page\"]\ncapabilities = [\"kv\", \"admin_page\"]\ntimeout_ms = 100\n[[settings]]\nkey = \"note\"\ntype = \"text\"\ndefault = \"默认备注\"\n",
    )
    .unwrap();
    let handler = process::build_handler(&dir, &manifest).expect("进程处理器应可构建");
    let mut kv = HashMap::new();
    kv.insert("views:1".to_string(), "2".to_string());
    let host = StubHost {
        kv: Mutex::new(kv),
        logs: Mutex::new(Vec::new()),
        settings: vec![("note".to_string(), "来自设置".to_string())],
        caps: ["kv", "admin_page"].iter().map(|s| s.to_string()).collect(),
    };
    (dir, handler, host)
}

#[tokio::test]
async fn process_plugin_filters_actions_and_admin_page() {
    if !python_available() {
        eprintln!("跳过：本机没有 python/python3");
        return;
    }
    let (dir, handler, host) = setup(PY_SRC);

    // 1) filter.content：读取 settings 并改写 html
    let out = handler
        .call(&host, "filter.content", r#"{"post_id":1,"html":"<p>hi</p>"}"#)
        .await
        .expect("filter 调用应成功")
        .expect("应有改写结果");
    assert!(out.contains("<p>hi</p><!--来自设置-->"), "实际: {out}");

    // 2) action.post.view：kv 快照进入，kv_set 写回宿主
    let _ = handler
        .call(&host, "action.post.view", r#"{"id":1}"#)
        .await
        .expect("action 调用应成功");
    assert_eq!(host.kv.lock().unwrap().get("views:1").map(|s| s.as_str()), Some("3"));
    assert!(host.logs.lock().unwrap().iter().any(|(_, m)| m == "view"));

    // 3) admin.page：output 为 {status, content-type, body} 字符串
    let page = handler
        .call(&host, "admin.page", r#"{"method":"GET","path":"/","query":{},"body":"","user_id":1}"#)
        .await
        .expect("admin.page 调用应成功")
        .expect("应有页面");
    assert!(page.contains(r#""status":200"#), "实际: {page}");
    assert!(page.contains("note=来自设置"), "实际: {page}");

    // 4) 未处理钩子：空对象 → None（不修改）
    let none = handler
        .call(&host, "filter.title", r#"{"post_id":1,"title":"t"}"#)
        .await
        .expect("未处理钩子不报错");
    assert!(none.is_none());

    // 4b) 响应里的 kv_incr：宿主原子自增生效（单次模式同样支持 kv_incr 字段）
    let none = handler
        .call(&host, "filter.excerpt", r#"{"post_id":1,"excerpt":"x"}"#)
        .await
        .expect("kv_incr 响应不应报错");
    assert!(none.is_none());
    assert_eq!(host.kv.lock().unwrap().get("oneshot-inc").map(String::as_str), Some("3"));

    // 5) 超时杀进程：清单 timeout_ms=100，慢钩子应在 ~100ms 被截断
    let start = std::time::Instant::now();
    let slow = tokio::time::timeout(
        Duration::from_millis(300),
        handler.call(&host, "action.slow", "{}"),
    )
    .await;
    assert!(slow.is_err(), "慢钩子应被外层超时截断");
    assert!(start.elapsed() < Duration::from_secs(3));

    let _ = std::fs::remove_dir_all(&dir);
}

const STREAM_SRC: &str = r#"
import json, sys, time

n = 0
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    req = json.loads(raw)
    hook = req.get("hook", "")
    data = req.get("input") or {}
    if hook == "filter.content":
        n += 1
        print(json.dumps({"output": {"html": str(data.get("html", "")) + "<!--n=%d-->" % n}}), flush=True)
    elif hook == "filter.title":
        print(json.dumps({"call": {"id": 7, "op": "kv_incr", "key": "views", "delta": 2}}), flush=True)
        while True:
            line = sys.stdin.readline()
            if not line:
                sys.exit(1)
            cr = (json.loads(line) or {}).get("call_result")
            if cr and cr.get("id") == 7:
                val = cr.get("value") if cr.get("ok") else "err:" + str(cr.get("error"))
                print(json.dumps({"output": {"title": str(data.get("title", "")) + ":" + str(val)}}), flush=True)
                break
    elif hook == "action.slow":
        time.sleep(5)
        print("{}", flush=True)
    else:
        print("{}", flush=True)
"#;

fn setup_stream() -> (PathBuf, std::sync::Arc<dyn NativePlugin>, StubHost) {
    let dir = std::env::temp_dir().join(format!(
        "pagella-plugin-stream-test-{}-{}",
        std::process::id(),
        pagella_core::util::random_hex(4)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plugin.py"), STREAM_SRC).unwrap();
    let manifest = PluginManifest::parse(
        "id = \"probe-stream\"\napi = 1\nentry = \"plugin.py\"\nstream = true\nhooks = [\"filter.content\", \"filter.title\"]\ncapabilities = [\"kv\"]\ntimeout_ms = 200\n",
    )
    .unwrap();
    let handler = process::build_handler(&dir, &manifest).expect("常驻进程处理器应可构建");
    let host = StubHost {
        kv: Mutex::new(HashMap::new()),
        logs: Mutex::new(Vec::new()),
        settings: vec![],
        caps: ["kv"].iter().map(|s| s.to_string()).collect(),
    };
    (dir, handler, host)
}

#[tokio::test]
async fn stream_plugin_reuses_worker_calls_back_and_recovers() {
    if !python_available() {
        eprintln!("跳过：本机没有 python/python3");
        return;
    }
    let (dir, handler, host) = setup_stream();

    // 1) 连续两次 filter.content：脚本内计数 n 从 1 递增到 2，说明复用同一个常驻进程
    let first = handler
        .call(&host, "filter.content", r#"{"post_id":1,"html":"<p>a</p>"}"#)
        .await
        .expect("首调用应成功")
        .expect("应有改写");
    assert!(first.contains("<!--n=1-->"), "实际: {first}");
    let second = handler
        .call(&host, "filter.content", r#"{"post_id":1,"html":"<p>b</p>"}"#)
        .await
        .expect("二次调用应成功")
        .expect("应有改写");
    assert!(second.contains("<!--n=2-->"), "复用同一工作进程时计数应到 2，实际: {second}");

    // 2) 回调：filter.title 里发起 kv_incr(id=7)，宿主执行后写回 call_result，插件读到后输出
    let t1 = handler
        .call(&host, "filter.title", r#"{"post_id":1,"title":"T"}"#)
        .await
        .expect("回调调用应成功")
        .expect("应有改写");
    assert!(t1.contains(r#""title":"T:2""#), "实际: {t1}");
    assert_eq!(host.kv.lock().unwrap().get("views").map(String::as_str), Some("2"));
    let t2 = handler
        .call(&host, "filter.title", r#"{"post_id":1,"title":"T"}"#)
        .await
        .expect("二次回调调用应成功")
        .expect("应有改写");
    assert!(t2.contains(r#""title":"T:4""#), "实际: {t2}");
    assert_eq!(host.kv.lock().unwrap().get("views").map(String::as_str), Some("4"));

    // 3) 超时杀进程：外层 300ms 截断慢调用（对应引擎的 timeout），被借出的工作进程随之销毁
    let slow = tokio::time::timeout(Duration::from_millis(300), handler.call(&host, "action.slow", "{}")).await;
    assert!(slow.is_err(), "慢调用应被超时截断");

    // 4) 恢复：下一次调用自动重建工作进程，计数从 1 重新开始
    let recovered = handler
        .call(&host, "filter.content", r#"{"post_id":1,"html":"<p>c</p>"}"#)
        .await
        .expect("超时后下一次调用应成功")
        .expect("应有改写");
    assert!(recovered.contains("<!--n=1-->"), "重建后计数应从 1 开始，实际: {recovered}");

    // 5) 并发两个调用：池按需扩展（≥2 个工作进程），两个都成功
    let h = &handler;
    let hs = &host;
    let (a, b) = tokio::join!(
        h.call(hs, "filter.content", r#"{"post_id":2,"html":"<p>x</p>"}"#),
        h.call(hs, "filter.content", r#"{"post_id":3,"html":"<p>y</p>"}"#)
    );
    assert!(a.expect("并发调用 A 应成功").unwrap().contains("<!--n="));
    assert!(b.expect("并发调用 B 应成功").unwrap().contains("<!--n="));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn missing_interpreter_or_bad_entry_is_not_runnable() {
    let dir = std::env::temp_dir().join(format!(
        "pagella-plugin-test-bad-{}-{}",
        std::process::id(),
        pagella_core::util::random_hex(4)
    ));
    std::fs::create_dir_all(&dir).unwrap();

    // entry 文件不存在
    let m = PluginManifest::parse("id = \"bad\"\napi = 1\nentry = \"nope.py\"").unwrap();
    let err = match process::build_handler(&dir, &m) { Ok(_) => panic!("不应可构建"), Err(e) => e };
    assert!(err.contains("不存在"), "实际: {err}");

    // .wasm 入口：明确提示 WASM 运行时未启用
    std::fs::write(dir.join("plugin.wasm"), b"\0asm").unwrap();
    let m = PluginManifest::parse("id = \"bad2\"\napi = 1\nentry = \"plugin.wasm\"").unwrap();
    let err = match process::build_handler(&dir, &m) { Ok(_) => panic!("不应可构建"), Err(e) => e };
    assert!(err.contains("WASM"), "实际: {err}");

    // runtime = "wasm"：即使有文件也不可执行
    let m = PluginManifest::parse("id = \"bad3\"\napi = 1\nentry = \"plugin.py\"\nruntime = \"wasm\"").unwrap();
    let err = match process::build_handler(&dir, &m) { Ok(_) => panic!("不应可构建"), Err(e) => e };
    assert!(err.contains("WASM"), "实际: {err}");

    // runtime = "native" 仅内置可用：清单解析阶段直接拒绝
    assert!(PluginManifest::parse("id = \"bad4\"\napi = 1\nentry = \"plugin.py\"\nruntime = \"native\"").is_err());

    // 路径穿越
    let m = PluginManifest::parse("id = \"bad5\"\napi = 1\nentry = \"../evil.py\"").unwrap();
    let err = match process::build_handler(&dir, &m) { Ok(_) => panic!("不应可构建"), Err(e) => e };
    assert!(err.contains("相对路径"), "实际: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}
