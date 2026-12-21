//! WebAuthn / 通行密钥（YubiKey、平台认证器、同步通行密钥）。
//!
//! - 注册：已登录用户在个人资料页绑定（须当前密码复验）后，浏览器调用
//!   `navigator.credentials.create()`，服务端用 webauthn-rs 校验后把
//!   `Passkey` 序列化存入 `webauthn_credentials`（schema 9）。
//! - 登录（第二步）：密码通过后若账号已注册任意凭据，先尝试 WebAuthn
//!   断言（`GET` 挑战 → 浏览器 `navigator.credentials.get()` → POST 断言）。
//!   无凭据的账号完全不受影响；断言失败可回退 TOTP/邮箱验证码（与现有
//!   第二步并行存在）。
//! - RP ID / Origin 取站点设置的 `site_url`（与同站部署一致）；回退到
//!   `config.server.public_url`，再回退到请求 Host。WebAuthn 要求安全上下文，
//!   浏览器桌面端只在 https（或 localhost 调试）可用。
//!
//! Registration / Authentication 状态只存在进程内存（`MemState`），5 分钟过期，
//! 与 `pending_2fa` 同口径。登录失败沿用现有登录限频/锁定键。

use std::sync::Arc;

use serde_json::{json, Value};
use webauthn_rs::prelude::*;

use pagella_core::repo;
use pagella_core::util::{now, random_hex, sha256_hex};

use crate::admin::{esc, fmt_dt, Actx};
use crate::AppState;

pub const WA_COOKIE: &str = "__Host-webauthn";

const WA_STATE_TTL: i64 = 300;
const WA_MAX_PER_USER: i64 = 10;

// ================= RP 构造 =================

/// 由站点设置/配置推导 (RP ID, Origin URL)。优先 site_url（后台“站点网址”），
/// 其次 config.server.public_url，最后回退到本次请求 Host（http 场景 Origin 为
/// http://host；WebAuthn 在非 localhost 的 http 下浏览器不会发起，此路径仅供
/// 本地调试，生产请配 https 的 site_url 或 public_url）。
pub(crate) fn rp_config(a: &Actx) -> Option<(String, Url)> {
    let base = {
        let site_url = a.st.site_opts().site_url_trimmed().trim().to_string();
        if !site_url.is_empty() {
            site_url
        } else if !a.st.cfg.server.public_url.trim().is_empty() {
            a.st.cfg.server.public_url.trim().trim_end_matches('/').to_string()
        } else {
            String::new()
        }
    };
    let (origin_str, rp_id) = if !base.is_empty() {
        let url = Url::parse(&base).ok()?;
        let host = url.host_str()?.to_string();
        (base.trim_end_matches('/').to_string(), host)
    } else {
        // 无站点网址配置：用请求 Host 兜底（多为本地调试）。
        let host = a
            .headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_string();
        if host.is_empty() {
            return None;
        }
        let scheme = if a.st.cfg.server.public_url.starts_with("https://") {
            "https"
        } else {
            "http"
        };
        (format!("{scheme}://{host}"), host.split(':').next().unwrap_or("").to_string())
    };
    let origin = Url::parse(&origin_str).ok()?;
    Some((rp_id, origin))
}

fn build_webauthn(a: &Actx) -> Result<Webauthn, String> {
    let (rp_id, origin) = rp_config(a).ok_or_else(|| "无法确定站点网址（请在后台设置站点网址为 https 地址）".to_string())?;
    let site_name = a.st.site_opts().get_or("site_name", "Pagella");
    let mut builder = WebauthnBuilder::new(&rp_id, &origin).map_err(|e| e.to_string())?;
    builder = builder.rp_name(&site_name);
    builder.build().map_err(|e| e.to_string())
}

fn user_uuid(uid: i64) -> Uuid {
    // WebAuthn 的 user.id 必须是稳定的（同一用户跨注册一致）；用 uid 派生确定性 UUID，
    // 避免每次注册生成随机值导致认证器侧难以按用户筛选。绑定关系仍由服务端表维护，
    // 该 UUID 只在本 RP 内有意义。
    let mut h = [0u8; 16];
    let digest = sha256_hex(format!("pagella-webauthn-user:{uid}").as_bytes());
    for i in 0..16 {
        h[i] = u8::from_str_radix(&digest[i * 2..i * 2 + 2], 16).unwrap_or(0);
    }
    Uuid::from_bytes(h)
}

async fn user_credentials(a: &Actx, uid: i64) -> Vec<Passkey> {
    let rows = repo::webauthn_list_user(&a.st.db, uid).await.unwrap_or_default();
    let mut out = Vec::new();
    for r in &rows {
        if let Ok(pk) = serde_json::from_str::<Passkey>(&r.cred_json) {
            out.push(pk);
        }
    }
    out
}

fn cred_id_hex(pk: &Passkey) -> String {
    hex::encode(pk.cred_id().as_slice())
}

fn prune_webauthn_mem(a: &Actx) {
    let t = now();
    let mut g = a.st.mem.lock().unwrap_or_else(|e| e.into_inner());
    g.pending_webauthn_reg.retain(|_, (_, exp)| *exp > t);
    g.pending_webauthn_auth.retain(|_, (_, exp, _)| *exp > t);
}

// ================= 注册（已登录，个人资料页/API 共用） =================

/// 开始注册：须当前密码复验（调用方先做）。返回挑战 JSON 直接下发浏览器。
pub(crate) async fn register_begin(a: &Actx, uid: i64) -> Result<Value, String> {
    prune_webauthn_mem(a);
    let user = repo::user_by_id(&a.st.db, uid)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| "用户不存在".to_string())?;
    if repo::webauthn_count_user(&a.st.db, uid).await.unwrap_or(0) >= WA_MAX_PER_USER {
        return Err(format!("已绑定 {WA_MAX_PER_USER} 个安全密钥，请先删除不再使用的密钥"));
    }
    let wa = build_webauthn(a)?;
    let existing = user_credentials(a, uid).await;
    let exclude: Vec<CredentialID> = existing.iter().map(|p| p.cred_id().clone()).collect();
    let (ccr, state) = wa
        .start_passkey_registration(user_uuid(uid), &user.mail, &user_display(&user), Some(exclude))
        .map_err(|e| e.to_string())?;
    let state_json = serde_json::to_string(&state).map_err(|e| e.to_string())?;
    a.st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_webauthn_reg
        .insert(uid, (state_json, now() + WA_STATE_TTL));
    let mut v = serde_json::to_value(&ccr).map_err(|e| e.to_string())?;
    // webauthn-rs 返回 {\"publicKey\": {...}}；网页/API 直接把内层 options 发给浏览器，
    // 前端脚本再把 challenge / user.id 等 base64url 串转成 Uint8Array。
    if let Some(pk) = v.get("publicKey").cloned() {
        v = pk;
    }
    Ok(v)
}

fn user_display(u: &pagella_core::models::User) -> String {
    if u.screen_name.trim().is_empty() {
        u.name.clone()
    } else {
        u.screen_name.clone()
    }
}

/// 完成注册：校验浏览器返回的凭据后落库。重复凭据 ID 直接拒绝（防同一密钥绑多账号）。
pub(crate) async fn register_finish(a: &Actx, uid: i64, label: &str, credential_json: &Value) -> Result<String, String> {
    prune_webauthn_mem(a);
    let state_json = {
        let mut g = a.st.mem.lock().unwrap_or_else(|e| e.into_inner());
        match g.pending_webauthn_reg.remove(&uid) {
            Some((s, exp)) if exp > now() => s,
            _ => return Err("没有进行中的安全密钥绑定，请重新点击开始绑定".to_string()),
        }
    };
    let state: PasskeyRegistration = serde_json::from_str(&state_json).map_err(|e| e.to_string())?;
    let cred: RegisterPublicKeyCredential =
        serde_json::from_value(credential_json.clone()).map_err(|e| e.to_string())?;
    let wa = build_webauthn(a)?;
    let passkey = wa.finish_passkey_registration(&cred, &state).map_err(|e| e.to_string())?;
    let cid_hex = cred_id_hex(&passkey);
    if repo::webauthn_by_cred_id(&a.st.db, &cid_hex).await.ok().flatten().is_some() {
        return Err("该安全密钥已绑定到某个账号，不能重复绑定".to_string());
    }
    let cred_json = serde_json::to_string(&passkey).map_err(|e| e.to_string())?;
    let transports = credential_json
        .get("response")
        .and_then(|r| r.get("transports"))
        .and_then(|t| t.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(","))
        .unwrap_or_default();
    let label = label.trim().chars().take(64).collect::<String>();
    repo::webauthn_insert(&a.st.db, uid, &cid_hex, &cred_json, &transports, &label)
        .await
        .map_err(|e| e.to_string())?;
    Ok(cid_hex)
}

/// 删除一枚自己的凭据（按行 id；越权删除（别人的行）返回 false）。
pub(crate) async fn delete_credential(a: &Actx, uid: i64, row_id: i64) -> bool {
    repo::webauthn_delete(&a.st.db, row_id, uid).await.unwrap_or(false)
}

pub(crate) async fn list_credentials_json(a: &Actx, uid: i64) -> Vec<Value> {
    let rows = repo::webauthn_list_user(&a.st.db, uid).await.unwrap_or_default();
    rows.iter()
        .map(|r| {
            json!({
                "id": r.id,
                "cred_id": r.cred_id,
                "label": r.label,
                "transports": r.transports,
                "created_at": r.created_at,
                "last_used_at": r.last_used_at,
            })
        })
        .collect()
}

// ================= 登录第二步 =================

/// 登录时是否应走 WebAuthn：账号已注册至少一枚凭据。
pub async fn user_has_credentials(st: &Arc<AppState>, uid: i64) -> bool {
    repo::webauthn_count_user(&st.db, uid).await.unwrap_or(0) > 0
}

/// 生成登录挑战并把会话状态存入内存；返回 (挑战 JSON, 会话 cookie 值)。
/// `bound_uid` = None 表示无密码的“仅安全密钥登录”（本版不开启；保留签名口子待后续开关）。
pub(crate) async fn auth_begin(a: &Actx, bound_uid: Option<i64>) -> Result<(Value, String), String> {
    prune_webauthn_mem(a);
    let creds: Vec<Passkey> = match bound_uid {
        Some(uid) => user_credentials(a, uid).await,
        None => Vec::new(),
    };
    if bound_uid.is_some() && creds.is_empty() {
        return Err("该账号未绑定安全密钥".to_string());
    }
    let wa = build_webauthn(a)?;
    let (rcr, state) = wa.start_passkey_authentication(&creds).map_err(|e| e.to_string())?;
    let state_json = serde_json::to_string(&state).map_err(|e| e.to_string())?;
    let sid = random_hex(24);
    a.st
        .mem
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_webauthn_auth
        .insert(sid.clone(), (state_json, now() + WA_STATE_TTL, bound_uid));
    let mut v = serde_json::to_value(&rcr).map_err(|e| e.to_string())?;
    if let Some(pk) = v.get("publicKey").cloned() {
        v = pk;
    }
    Ok((v, sid))
}

/// 完成登录断言校验：成功返回 (uid, 凭据行 id)。校验状态一次性作废（防重放）。
pub(crate) async fn auth_finish(a: &Actx, sid: &str, assertion_json: &Value) -> Result<(i64, i64), String> {
    prune_webauthn_mem(a);
    let (state_json, bound_uid) = {
        let mut g = a.st.mem.lock().unwrap_or_else(|e| e.into_inner());
        match g.pending_webauthn_auth.remove(sid) {
            Some((s, exp, b)) if exp > now() => (s, b),
            _ => return Err("安全密钥验证已过期，请重新登录".to_string()),
        }
    };
    let state: PasskeyAuthentication = serde_json::from_str(&state_json).map_err(|e| e.to_string())?;
    let assertion: PublicKeyCredential =
        serde_json::from_value(assertion_json.clone()).map_err(|e| e.to_string())?;
    let wa = build_webauthn(a)?;
    let result = wa.finish_passkey_authentication(&assertion, &state).map_err(|e| e.to_string())?;
    let cid_hex = hex::encode(result.cred_id().as_slice());
    let row = repo::webauthn_by_cred_id(&a.st.db, &cid_hex)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| "未知的安全密钥凭据".to_string())?;
    if let Some(bound) = bound_uid {
        if row.user_id != bound {
            return Err("安全密钥与当前账号不匹配".to_string());
        }
    }
    // 计数器/状态推进：needs_update 时按库内最新凭据做 update_credential 再回写。
    if result.needs_update() {
        if let Ok(mut pk) = serde_json::from_str::<Passkey>(&row.cred_json) {
            let _changed = pk.update_credential(&result);
            if let Ok(s) = serde_json::to_string(&pk) {
                let _ = repo::webauthn_touch(&a.st.db, row.id, &s).await;
            }
        }
    } else {
        let _ = repo::webauthn_touch(&a.st.db, row.id, &row.cred_json).await;
    }
    Ok((row.user_id, row.id))
}

// ================= 个人资料页（HTML + 内联脚本） =================

pub(crate) async fn profile_section(a: &Actx, uid: i64) -> String {
    let rows = repo::webauthn_list_user(&a.st.db, uid).await.unwrap_or_default();
    let mut list = String::new();
    let tz = a.tz();
    for r in &rows {
        let used = if r.last_used_at > 0 {
            esc(&fmt_dt(r.last_used_at, &tz, "%Y-%m-%d %H:%M"))
        } else {
            "尚未使用".to_string()
        };
        let label = if r.label.trim().is_empty() {
            "未命名密钥".to_string()
        } else {
            r.label.clone()
        };
        list.push_str(&format!(
            "<li class=\"wa-item\"><div><b>{label}</b>{trans}<span class=\"muted small\">绑定于 {created} · 最近使用 {used}</span></div><form method=\"post\" action=\"/admin/profile/webauthn/delete\" class=\"inline-form\">{csrf}<input type=\"hidden\" name=\"id\" value=\"{id}\"><button class=\"btn btn--danger btn--sm\" type=\"submit\" data-confirm=\"确认删除该安全密钥？删除后无法用它登录。\">删除</button></form></li>",
            label = esc(&label),
            trans = if r.transports.trim().is_empty() {
                String::new()
            } else {
                format!("<span class=\"muted small\">（{}）</span>", esc(&r.transports))
            },
            created = esc(&fmt_dt(r.created_at, &tz, "%Y-%m-%d %H:%M")),
            used = used,
            csrf = a.form_hidden(),
            id = r.id,
        ));
    }
    if rows.is_empty() {
        list.push_str("<li class=\"muted\">尚未绑定安全密钥（YubiKey、Windows Hello、手机通行密钥均可）。</li>");
    }
    format!(
        concat!(
            "<p class=\"lead\">安全密钥是两步验证的一种方式：密码通过后，浏览器会调起你的 YubiKey / 指纹 / 面容完成验证。密钥本身不存密码，任何人拿到密钥也无法反推你的密码；一枚密钥同一时间只能绑定一个账号。</p>",
            "<ul class=\"wa-list\">{list}</ul>",
            "<form method=\"post\" action=\"/admin/profile/webauthn/register-begin\" id=\"wa-begin-form\" class=\"form inline-form\">",
            "{csrf}<label>密钥名称（可选）<input name=\"label\" maxlength=\"64\" placeholder=\"例如：家里的 YubiKey\"></label><label>当前密码<input type=\"password\" name=\"password\" autocomplete=\"current-password\" required></label>",
            "<button class=\"btn\" type=\"submit\" id=\"wa-begin-btn\">开始绑定安全密钥</button></form>",
            "<p class=\"muted small\" id=\"wa-msg\" role=\"status\"></p>",
            "<script nonce=\"{nonce}\">",
            "document.getElementById('wa-begin-form').addEventListener('submit', async (ev) => {{",
            "  ev.preventDefault();",
            "  const msg = document.getElementById('wa-msg');",
            "  const btn = document.getElementById('wa-begin-btn');",
            "  const fd = new FormData(ev.target);",
            "  msg.textContent = '正在向浏览器请求创建凭据…请按指纹 / 触碰密钥。'; btn.disabled = true;",
            "  try {{",
            "    const r = await fetch('/admin/profile/webauthn/register-begin', {{method:'POST', body: fd}});",
            "    const opts = await r.json();",
            "    if (!r.ok) throw new Error(opts.error || '开始绑定失败');",
            "    const b64d = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/').padEnd(Math.ceil(s.length / 4) * 4, '=')), (c) => c.charCodeAt(0));",
            "    const b64e = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf))).replace(/[+]/g, '-').replace(/[/]/g, '_').replace(/=+$/, '');",
            "    if (opts.challenge) opts.challenge = b64d(opts.challenge);",
            "    if (opts.user && opts.user.id) opts.user.id = b64d(opts.user.id);",
            "    (opts.excludeCredentials || []).forEach((c) => {{ if (c.id) c.id = b64d(c.id); }});",
            "    const att = await navigator.credentials.create({{publicKey: opts}});",
            "    const attJson = {{ id: att.id, rawId: b64e(att.rawId), type: att.type, response: {{ attestationObject: b64e(att.response.attestationObject), clientDataJSON: b64e(att.response.clientDataJSON), transports: att.response.getTransports ? att.response.getTransports() : [] }} }};",
            "    const body = new FormData();",
            "    body.set('csrf_token', fd.get('csrf_token')); body.set('label', fd.get('label') || '');",
            "    body.set('credential', JSON.stringify(attJson));",
            "    const r2 = await fetch('/admin/profile/webauthn/register-finish', {{method:'POST', body}});",
            "    const out = await r2.json();",
            "    if (!r2.ok) throw new Error(out.error || '绑定失败');",
            "    msg.textContent = '绑定成功，刷新页面即可见。'; location.reload();",
            "  }} catch (e) {{ msg.textContent = '绑定失败：' + e.message; btn.disabled = false; }}",
            "}});",
            "</script>",
        ),
        list = list,
        csrf = a.form_hidden(),
        nonce = a.nonce,
    )
}
