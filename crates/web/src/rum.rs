//! RUM（真实用户性能监测）采集：`POST /_rum`。
//!
//! 前端在 `pagehide` 时用 `navigator.sendBeacon` 上报一次本页的
//! Navigation Timing 分阶段耗时（单位：相对 navigationStart 的整数毫秒）：
//! `{p: pathname, t: navType, ttfb, fcp, dcl, load}`。
//!
//! 端点公开、无鉴权，但严格限流（每 IP 每分钟 + 每包 ≤2KB）并静默丢弃非法样本
//! （一律 204，不给探测者任何回显）。样本保留 30 天，通过
//! `GET /api/v1/rum/summary?days=7`（管理员令牌）以 p50/p75/p95 聚合查看。

use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::Response;
use pagella_core::util::now;
use std::sync::Arc;

use crate::{client_ip_prefix, peer_ip_of, AppState};

/// 每 IP 每分钟最多接收的样本数（正常浏览远低于此值；超限静默丢弃）。
const RUM_RATE_MAX: usize = 120;
const RUM_RATE_WINDOW_SECS: i64 = 60;
/// 样本保留期：30 天。
const RUM_KEEP_SECS: i64 = 30 * 86_400;
/// 单个样本的耗时上限（毫秒）：超过视为异常/伪造，丢弃。
const RUM_MS_CAP: f64 = 600_000.0;

fn no_content() -> Response {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(Body::empty())
        .expect("204 响应构造")
}

fn ms(v: Option<f64>) -> Option<i64> {
    match v {
        Some(x) if x.is_finite() && (0.0..=RUM_MS_CAP).contains(&x) => Some(x.round() as i64),
        _ => None,
    }
}

/// 规范化上报的路径：去掉查询串/片段、控制字符，最长 200 字符；必须形如 `/...`。
fn clean_path(p: Option<&str>) -> String {
    let raw = p.unwrap_or("");
    let cut = raw.split(['?', '#']).next().unwrap_or("");
    let mut out = String::with_capacity(cut.len().min(200));
    for ch in cut.chars().take(200) {
        if !ch.is_control() {
            out.push(ch);
        }
    }
    if out.is_empty() || !out.starts_with('/') {
        "/".to_string()
    } else {
        out
    }
}

/// `POST /_rum` 处理：永远 204（限流/非法/写库失败都静默）。
pub async fn rum_post(st: Arc<AppState>, req: Request) -> Response {
    let peer = peer_ip_of(&req);
    let ip = client_ip_prefix(&st, req.headers(), peer.as_deref());
    if !st.rate_limit_with("rum:", &ip, RUM_RATE_MAX, RUM_RATE_WINDOW_SECS) {
        return no_content();
    }
    let Ok(body) = axum::body::to_bytes(req.into_body(), 2048).await else {
        return no_content();
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return no_content();
    };
    let path = clean_path(v.get("p").and_then(|x| x.as_str()));
    let nav_type = v
        .get("t")
        .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
        .clamp(0, 9);
    let ttfb = ms(v.get("ttfb").and_then(|x| x.as_f64()));
    let fcp = ms(v.get("fcp").and_then(|x| x.as_f64()));
    let dcl = ms(v.get("dcl").and_then(|x| x.as_f64()));
    let load = ms(v.get("load").and_then(|x| x.as_f64()));
    // 至少一个有效耗时才入库，避免被垃圾请求撑大表
    if ttfb.is_none() && fcp.is_none() && dcl.is_none() && load.is_none() {
        return no_content();
    }
    let ts = now();
    let res = sqlx::query(
        "INSERT INTO rum_samples(created_at, path, nav_type, ttfb, fcp, dcl, load_ms) VALUES(?,?,?,?,?,?,?)",
    )
    .bind(ts)
    .bind(&path)
    .bind(nav_type)
    .bind(ttfb)
    .bind(fcp)
    .bind(dcl)
    .bind(load)
    .execute(&st.db.pool)
    .await;
    if let Err(e) = res {
        tracing::debug!("rum 样本入库失败：{e}");
        return no_content();
    }
    // 低频率顺手清理过期样本（约 1/32 的请求触发一次；有 created_at 索引，代价很小）
    if ts.rem_euclid(32) == 0 {
        let _ = sqlx::query("DELETE FROM rum_samples WHERE created_at < ?")
            .bind(ts - RUM_KEEP_SECS)
            .execute(&st.db.pool)
            .await;
    }
    no_content()
}
