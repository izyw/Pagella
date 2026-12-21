use super::*;

pub(crate) async fn ext_proxy(c: &Ctx, pid: &str, rest: &[&str], method: &Method) -> Response {
    let path = rest.join("/");
    let mut q = serde_json::Map::new();
    for (k, v) in &c.query {
        q.insert(k.clone(), Value::String(v.clone()));
    }
    let body: Value = if c.body.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(&c.body) {
            Ok(v) => v,
            Err(_) => Value::String(String::from_utf8_lossy(&c.body).to_string()),
        }
    };
    let input = json!({
        "method": method.as_str(),
        "path": path,
        "query": q,
        "body": body,
        "user": {"id": c.actor.user.id, "name": c.actor.user.name, "role": c.actor.user.role},
    })
    .to_string();
    let Some(out) = c.st.plugins.api_route(pid, &c.st.db, &input).await else {
        return api_err(StatusCode::NOT_FOUND, "not_found", "插件不存在、未启用或未开放 API");
    };
    let parsed: Value = match serde_json::from_str(&out) {
        Ok(v) => v,
        Err(_) => return api_err(StatusCode::BAD_GATEWAY, "bad_gateway", "插件返回的响应不是合法 JSON"),
    };
    if let Some(obj) = parsed.as_object() {
        if obj.contains_key("status") && obj.contains_key("body") {
            let code = obj.get("status").and_then(|x| x.as_u64()).unwrap_or(200) as u16;
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
            let b = obj.get("body").cloned().unwrap_or(Value::Null);
            return json_response(status, &b);
        }
    }
    json_response(StatusCode::OK, &parsed)
}

/// `GET /api/v1/rum/summary?days=7`：真实用户性能样本的分位聚合（仅管理员）。
/// 返回各指标（ttfb / fcp / dcl / load）的 count、p50、p75、p95，以及样本数前 10 的路径。
pub(crate) async fn rum_summary(c: &Ctx) -> Response {
    use sqlx::Row as _;
    if c.actor.user.role != "admin" {
        return api_err(StatusCode::FORBIDDEN, "forbidden", "需要管理员权限");
    }
    let days: i64 = c
        .query
        .get("days")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(7)
        .clamp(1, 90);
    let since = pagella_core::util::now() - days * 86_400;
    let rows = match sqlx::query(
        "SELECT created_at, path, nav_type, ttfb, fcp, dcl, load_ms FROM rum_samples WHERE created_at >= ? ORDER BY id DESC LIMIT 200000",
    )
    .bind(since)
    .fetch_all(&c.st.db.pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &format!("查询样本失败：{e}"))
        }
    };
    fn pct(sorted: &[i64], p: f64) -> Option<i64> {
        if sorted.is_empty() {
            return None;
        }
        let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
        Some(sorted[idx.min(sorted.len() - 1)])
    }
    fn metric(v: &mut [i64]) -> serde_json::Value {
        v.sort_unstable();
        json!({
            "count": v.len(),
            "p50": pct(v, 0.50),
            "p75": pct(v, 0.75),
            "p95": pct(v, 0.95),
        })
    }
    let (mut ttfb, mut fcp, mut dcl, mut load): (Vec<i64>, Vec<i64>, Vec<i64>, Vec<i64>) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut per_path: std::collections::HashMap<String, (usize, Vec<i64>)> = std::collections::HashMap::new();
    for r in &rows {
        let t: Option<i64> = r.try_get("ttfb").ok().flatten();
        let f: Option<i64> = r.try_get("fcp").ok().flatten();
        let d: Option<i64> = r.try_get("dcl").ok().flatten();
        let l: Option<i64> = r.try_get("load_ms").ok().flatten();
        if let Some(x) = t {
            ttfb.push(x);
        }
        if let Some(x) = f {
            fcp.push(x);
        }
        if let Some(x) = d {
            dcl.push(x);
        }
        if let Some(x) = l {
            load.push(x);
        }
        if let (Some(x), Ok(p)) = (t, r.try_get::<String, _>("path")) {
            let e = per_path.entry(p).or_insert((0usize, Vec::new()));
            e.0 += 1;
            if e.1.len() < 500 {
                e.1.push(x);
            }
        }
    }
    let mut top: Vec<serde_json::Value> = per_path
        .into_iter()
        .map(|(path, (n, mut v))| {
            v.sort_unstable();
            json!({"path": path, "samples": n, "ttfb_p75": pct(&v, 0.75)})
        })
        .collect();
    top.sort_by(|a, b| {
        b.get("samples").and_then(|x| x.as_u64()).unwrap_or(0)
            .cmp(&a.get("samples").and_then(|x| x.as_u64()).unwrap_or(0))
    });
    top.truncate(10);
    json_response(
        StatusCode::OK,
        &json!({
            "days": days,
            "samples": rows.len(),
            "metrics": {
                "ttfb": metric(&mut ttfb),
                "fcp": metric(&mut fcp),
                "dcl": metric(&mut dcl),
                "load": metric(&mut load),
            },
            "top_paths": top,
        }),
    )
}
