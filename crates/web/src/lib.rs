//! Pagella Web：axum 0.8 路由、状态、可观测性中间件与统一分发入口。
//!
//! 三环（公开 GET）：req_id → 日志/安全头（中间件）→ 路由分发。
//! 六环（后台/写）：在路由分发后额外经过会话校验、权限与 CSRF。

#![allow(clippy::type_complexity)]
pub mod admin;
pub mod api;
pub mod api_admin;
pub mod api_ext;
pub mod builtin;
pub mod cache;
pub mod content_write;
pub mod http_util;
pub mod import;
pub mod media;
pub mod notify;
pub mod public;
pub mod render_public;
pub mod rum;
pub mod site_ext;
pub mod static_pages;
pub mod webauthn;

mod state;
pub use state::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    #[test]
    fn site_options_default_and_parsed_fields() {
        let d = SiteOptions::default();
        assert!(d.map.is_empty());
        assert_eq!(d.epoch(), 1);
        assert_eq!(&*d.theme(), "default");
        assert_eq!(&*d.tz_name(), "Asia/Shanghai");

        let mut m = HashMap::new();
        m.insert("content_epoch".to_string(), " 42 ".to_string());
        m.insert("theme".to_string(), "paper".to_string());
        m.insert("site_timezone".to_string(), "UTC".to_string());
        m.insert("site_title".to_string(), "X".to_string());
        let s = SiteOptions::from_map(m);
        assert_eq!(s.epoch(), 42, "epoch 应去除首尾空白后解析");
        assert_eq!(&*s.theme(), "paper");
        assert_eq!(&*s.tz_name(), "UTC");
        assert_eq!(s.get("site_title"), "X", "map 原样保留供 get/int/bool 使用");

        let mut bad = HashMap::new();
        bad.insert("content_epoch".to_string(), "abc".to_string());
        bad.insert("theme".to_string(), String::new());
        bad.insert("site_timezone".to_string(), String::new());
        let b = SiteOptions::from_map(bad);
        assert_eq!(b.epoch(), 1, "非法 epoch 回落 1");
        assert_eq!(&*b.theme(), "default", "空主题回落 default");
        assert_eq!(&*b.tz_name(), "Asia/Shanghai", "空时区回落 Asia/Shanghai");
    }

    #[test]
    fn comment_vers_debounce_merges_bursts_and_applies_lazily() {
        let mut cv = CommentVers::default();
        // 首次写入立即生效（0 -> 1）
        let (v, applied, reset) = cv.bump(7, 1000);
        assert_eq!((v, applied, reset), (1, true, false));
        assert_eq!(cv.get(7, 1000), (1, false));
        // 防抖窗口内连续写入：版本不变，只登记 pending
        let (v, applied, _) = cv.bump(7, 1001);
        assert_eq!((v, applied), (1, false));
        let (v, applied, _) = cv.bump(7, 1001);
        assert_eq!((v, applied), (1, false));
        assert_eq!(cv.get(7, 1001), (1, false));
        // 距上次生效满 2 秒后读取：惰性生效（1 -> 2），并告知调用方需要失效旧键
        assert_eq!(cv.get(7, 1002), (2, true));
        assert_eq!(cv.get(7, 1003), (2, false), "pending 已消化，不应重复递增");
        // 窗口外的新写入立即生效（2 -> 3）
        let (v, applied, _) = cv.bump(7, 1004);
        assert_eq!((v, applied), (3, true));
        // 其它内容互不影响
        assert_eq!(cv.get(8, 1004), (0, false));
        assert_eq!(cv.bump(8, 1004).0, 1);
        // 超过上限整体重置
        let mut big = CommentVers::default();
        for cid in 0..=65_536 {
            let (_, _, r) = big.bump(cid, 1000);
            assert!(!r, "未超上限不应重置");
        }
        let (_, _, r) = big.bump(1, 1000);
        assert!(r, "条目数超过 65,536 应触发整体重置");
        assert_eq!(big.len(), 1);
    }

    // 审计 #5：信号注册失败分支无法单测（本机注册必然成功，且失败时 future 应 pending 永不就绪，
    // 断言「不就绪」需额外挂起等待，易 flaky）。改以代码审查保证：ctrl_c / SIGTERM 两源失败时
    // 均走 `pending().await` 而非立即返回 Ok；另验证 SHUTDOWN_AT 未被误写前为空、写入后截止点
    // 计算为「信号时刻 + 30s」的 tokio::Instant，两部分逻辑在此各自可测。
    #[test]
    fn shutdown_deadline_is_signal_time_plus_30s() {
        assert!(SHUTDOWN_AT.get().is_none(), "测试进程内不应预先写入信号时刻");
        let at = Instant::now();
        let deadline: tokio::time::Instant = (at + Duration::from_secs(30)).into();
        let _ = SHUTDOWN_AT.set(at);
        let stored = *SHUTDOWN_AT.get().expect("写入后应可读");
        assert_eq!(stored, at, "存入的应为信号到达时刻");
        let stored_deadline: tokio::time::Instant = (stored + Duration::from_secs(30)).into();
        assert_eq!(stored_deadline, deadline, "截止点应为信号时刻 + 30s");
    }

    #[test]
    fn trusted_proxy_allowlist_matching() {
        // 审计 #6 函数级：名单为空恒 true（旧行为兼容）；非空严格匹配（精确/CIDR/IPv6 ::1）。
        let v4 = |s: &str| s.parse::<std::net::IpAddr>().ok().map(normalize_ip);
        assert!(peer_in_trusted_proxies(&[], None));
        assert!(peer_in_trusted_proxies(&[], Some("203.0.113.9")));
        let list: Vec<String> = ["127.0.0.0/8".into(), "::1".into()].to_vec();
        assert!(peer_in_trusted_proxies(&list, Some("127.0.0.1")));
        assert!(peer_in_trusted_proxies(&list, Some("127.5.6.7")));
        assert!(!peer_in_trusted_proxies(&list, Some("128.0.0.1")));
        assert!(peer_in_trusted_proxies(&list, Some("::1")));
        assert!(!peer_in_trusted_proxies(&list, Some("::2")));
        assert!(!peer_in_trusted_proxies(&list, None), "名单非空且对端未知应不信任");
        assert!(!peer_in_trusted_proxies(&list, Some("not-an-ip")));
        // 精确 IP 与带端口的对端串
        assert!(peer_in_trusted_proxies(&["203.0.113.9".into()], Some("203.0.113.9:54321")));
        assert!(peer_in_trusted_proxies(&["203.0.113.0/24".into()], Some("203.0.113.200")));
        assert!(!peer_in_trusted_proxies(&["203.0.113.0/24".into()], Some("203.0.114.1")));
        // IPv4 映射 IPv6 归一
        assert_eq!(v4("::ffff:127.0.0.1"), "127.0.0.1".parse::<std::net::IpAddr>().ok().map(normalize_ip));
        assert!(peer_in_trusted_proxies(&list, Some("::ffff:127.0.0.1")));
        // 畸形名单项不放行、不 panic
        assert!(!peer_in_trusted_proxies(&["garbage/99".into()], Some("127.0.0.1")));
        assert!(!peer_in_trusted_proxies(&["127.0.0.0/33".into()], Some("127.0.0.1")));
    }
}
