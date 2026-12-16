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
