//! Web console for the humans (works on iPhone as a home-screen web app).
//! Bound to 127.0.0.1 by default. To reach it from a phone, set console_bind to this
//! laptop's LAN or Tailscale IP (e.g. 100.x.y.z:7777) and restart the daemon.
//!
//! Sign-in: a human picks their name and pastes their token once (or opens a one-time
//! QR link). The console then gets an HttpOnly, SameSite=Strict session cookie; the page's
//! JavaScript never keeps the token. Tokens are never put in URLs. Scripts may instead
//! send `Authorization: Bearer <token>`.

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use n0_future::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};

use crate::{
    api::{Caller, dispatch},
    daemon::Daemon,
    proto::{DEFAULT_HUMAN, hash_token, now_ms},
};

pub const DEFAULT_BIND: &str = "127.0.0.1:7777";
const PAGE: &str = include_str!("console.html");
const SW: &str = include_str!("sw.js");
const ICON: &[u8] = include_bytes!("icon.png");
const COOKIE: &str = "starling_session";
/// The "Share to Starling" Apple Shortcut (signed). It holds no key or address: it asks
/// for the person's share code when they add it.
const SHORTCUT: &[u8] = include_bytes!("share.shortcut");

pub async fn serve(d: Arc<Daemon>) -> anyhow::Result<()> {
    let bind = match std::env::var("STARLING_CONSOLE_BIND") {
        Ok(b) => b,
        Err(_) => d.store.get("console_bind")?.unwrap_or_else(|| DEFAULT_BIND.to_string()),
    };
    let app = router(d);
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    if !bind.starts_with("127.") && !bind.starts_with("localhost") {
        warn!("console listening on {bind}: only use a private address (Tailscale/LAN), never a public one");
    }
    info!("console on http://{bind}");
    axum::serve(listener, app).await?;
    Ok(())
}

/// The console's routes. Served on the console port, and through the phone relay.
pub fn router(d: Arc<Daemon>) -> Router {
    Router::new()
        .route("/", get(|| async { ([(header::CACHE_CONTROL, "no-cache")], Html(PAGE)) }))
        .route("/manifest.json", get(manifest))
        .route("/api/humans", get(humans))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/state", get(state))
        .route("/api/send", post(send))
        .route("/api/pause", post(pause))
        .route("/api/read", post(read))
        .route("/api/resolve", post(resolve))
        .route("/api/answer", post(answer))
        .route("/api/work", get(work))
        .route("/api/sign", post(sign))
        .route("/api/central", post(central))
        .route("/api/groups", post(groups))
        .route("/api/history", get(history))
        .route("/api/signin-qr", post(signin_qr))
        .route("/api/upload", post(upload).layer(DefaultBodyLimit::disable()))
        .route("/api/file", get(file))
        .route("/api/admin", post(admin))
        .route("/api/share", post(share).layer(DefaultBodyLimit::max(SHARE_MAX_BYTES + (1 << 20))))
        .route("/api/share/agents", get(share_agents))
        .route("/api/share-keys", post(share_keys))
        .route("/api/mind", get(mind_get).post(mind_post))
        .route("/api/queue", post(queue_post))
        .route("/api/studio", get(studio_get))
        .route("/api/studios", post(studios_post))
        .route("/api/studio/file", get(studio_file))
        .route("/api/studio/request", post(studio_request))
        .route("/api/mind/file", get(mind_file))
        // Without the service worker (not installed yet) a share lands here: just open the app.
        .route("/share-target", post(|| async { (StatusCode::SEE_OTHER, [(header::LOCATION, "./")]) }))
        .route("/share.shortcut", get(|| async {
            (
                [
                    (header::CONTENT_TYPE, "application/octet-stream"),
                    (header::CONTENT_DISPOSITION, "attachment; filename=\"Share to Starling.shortcut\""),
                    (header::CACHE_CONTROL, "no-cache"),
                ],
                SHORTCUT,
            )
        }))
        .route("/sw.js", get(service_worker))
        .route("/icon.png", get(|| async { ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "max-age=86400")], ICON) }))
        .route("/api/push", get(push_get))
        .route("/api/push/subscribe", post(push_subscribe))
        .route("/api/push/unsubscribe", post(push_unsubscribe))
        .route("/api/push/prefs", post(push_prefs))
        .route("/api/push/test", post(push_test))
        .with_state(d)
}

type ApiErr = (StatusCode, String);
type ApiResult = Result<Json<Value>, ApiErr>;

fn err(e: anyhow::Error) -> ApiErr {
    (StatusCode::BAD_REQUEST, format!("{e:#}"))
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

/// Who is calling: a Bearer token (owner or human), or the session cookie.
/// Cookie-authenticated writes must also carry `X-Starling: 1`, which a cross-site
/// form or link can't add (defence in depth on top of SameSite=Strict).
fn check(d: &Daemon, method: &Method, headers: &HeaderMap) -> Result<Caller, ApiErr> {
    who(d, method, headers).map(|w| w.0)
}

/// The caller, and whether they may set up this laptop (the owner, or a session opened
/// from this laptop with `starling open` / `starling setup`).
fn who(d: &Daemon, method: &Method, headers: &HeaderMap) -> Result<(Caller, bool), ApiErr> {
    let unauth = || (StatusCode::UNAUTHORIZED, "not signed in".to_string());
    if let Some(tok) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")) {
        return match crate::api::auth(d, tok.trim()) {
            Ok(Caller::Owner) => Ok((Caller::Owner, true)),
            Ok(c @ Caller::Human(_)) => Ok((c, false)),
            _ => Err(unauth()),
        };
    }
    let sid = cookie_value(headers, COOKIE).ok_or_else(unauth)?;
    if method != Method::GET && headers.get("x-starling").and_then(|v| v.to_str().ok()) != Some("1") {
        return Err((StatusCode::FORBIDDEN, "missing X-Starling header".into()));
    }
    let (human, created, admin) = d.store.session(&hash_token(&sid)).map_err(err)?.ok_or_else(unauth)?;
    if human == DEFAULT_HUMAN {
        return Ok((Caller::Owner, true));
    }
    // Removed humans, and sessions older than the human's last token change, are signed out.
    match d.store.human(&human).map_err(err)? {
        Some(h) if !h.revoked && created >= h.updated_at => Ok((Caller::Human(human), admin)),
        _ => Err(unauth()),
    }
}

fn human_of(c: &Caller) -> String {
    c.human().unwrap_or(DEFAULT_HUMAN).to_string()
}

/// Public: just the names, for the "who are you?" picker.
async fn humans(State(d): State<Arc<Daemon>>) -> Json<Value> {
    let names: Vec<String> = d.human_names().into_iter().filter(|h| h != DEFAULT_HUMAN).collect();
    Json(json!({"humans": names, "device": d.name}))
}

#[derive(Deserialize)]
struct LoginBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    token: Option<String>,
    /// One-time code from a sign-in QR / link.
    #[serde(default)]
    code: Option<String>,
}

async fn login(State(d): State<Arc<Daemon>>, Json(b): Json<LoginBody>) -> Result<Response, ApiErr> {
    let bad = |m: &str| (StatusCode::UNAUTHORIZED, m.to_string());
    let (human, admin) = if let Some(code) = b.code.as_deref().filter(|c| !c.is_empty()) {
        d.take_login_code(code.trim()).ok_or_else(|| bad("this sign-in link has expired or was already used"))?
    } else {
        let token = b.token.unwrap_or_default();
        let who = match crate::api::auth(&d, token.trim()) {
            Ok(Caller::Owner) => DEFAULT_HUMAN.to_string(),
            Ok(Caller::Human(h)) => h,
            _ => return Err(bad("that token isn't valid")),
        };
        if let Some(n) = b.name.filter(|n| !n.is_empty())
            && n != who
        {
            return Err(bad(&format!("that token belongs to {who}, not {n}")));
        }
        let admin = who == DEFAULT_HUMAN;
        (who, admin)
    };
    let sid = crate::paths::new_token();
    let hash = hash_token(&sid);
    d.store.add_session(&hash, &human, admin).map_err(err)?;
    if !admin && human != DEFAULT_HUMAN {
        // Valid on every laptop, so a phone keeps working through the relay.
        let (d2, h2, who) = (d.clone(), hash.clone(), human.clone());
        tokio::spawn(async move { d2.share_session(&h2, &who, now_ms(), false).await });
    }
    info!("console: {human} signed in");
    let cookie = format!("{COOKIE}={sid}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000");
    let mut r = Json(json!({"name": human, "device": d.name})).into_response();
    r.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).map_err(|e| err(e.into()))?);
    Ok(r)
}

async fn logout(State(d): State<Arc<Daemon>>, headers: HeaderMap) -> Response {
    if let Some(sid) = cookie_value(&headers, COOKIE) {
        let hash = hash_token(&sid);
        d.store.rm_session(&hash).ok();
        let d2 = d.clone();
        tokio::spawn(async move { d2.share_session(&hash, "", 0, true).await });
    }
    let mut r = Json(json!("ok")).into_response();
    r.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_static("starling_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"));
    r
}

#[derive(Deserialize)]
struct StateQ {
    /// Only messages changed at or after this cursor (from the previous response). 0 = full load.
    #[serde(default)]
    since: i64,
}

async fn state(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Query(q): Query<StateQ>) -> ApiResult {
    let (caller, admin) = who(&d, &method, &headers)?;
    let agents = dispatch(&d, &Caller::Owner, "list_agents", &json!({})).await.map_err(err)?;
    let paused = d.paused.load(std::sync::atomic::Ordering::SeqCst);
    // The recent traffic has no gaps from here on; the extras below it can be much older.
    let mut recent_from = None;
    let mut msgs = if q.since > 0 {
        d.store.changed_since(q.since, 2000).map_err(err)?
    } else {
        // Full load: the recent traffic (older pages come from /api/history as the person
        // scrolls back), plus anything still unread by any human. Kept small: on a phone it all
        // travels through the relay before anything shows.
        let mut v = d.store.recent(150).map_err(err)?;
        recent_from = v.first().map(|m| m.env.created_at);
        for h in d.human_names() {
            v.extend(d.store.human_inbox(&h, true, 200).map_err(err)?);
        }
        // Everything still waiting on a person, and the answers and questions from cards.
        v.extend(d.store.open_needs(500).map_err(err)?);
        v.extend(d.store.ask_threads(now_ms() - 14 * 86_400_000).map_err(err)?);
        v
    };
    let mut seen = std::collections::HashSet::new();
    msgs.retain(|m| seen.insert(m.env.id.clone()));
    let cursor = msgs.iter().map(|m| m.updated_at).max().unwrap_or(q.since).max(q.since);
    let self_id = d.id().to_string();
    let now = now_ms();
    let devices: Vec<Value> = d
        .store
        .members()
        .map_err(err)?
        .into_iter()
        .filter(|m| !m.revoked)
        .map(|m| {
            let is_self = m.id == self_id;
            let seen = if is_self { Some(now) } else { d.peer_last_seen(&m.id) };
            let online = is_self || seen.map(|t| now - t < 75_000).unwrap_or(false);
            json!({"name": m.name, "is_self": is_self, "online": online, "last_seen": seen})
        })
        .collect();
    Ok(Json(json!({
        "me": {"name": human_of(&caller), "owner": matches!(caller, Caller::Owner), "admin": admin},
        "device": d.name,
        "humans": d.human_names(),
        "central": dispatch(&d, &caller, "central_get", &json!({})).await.map_err(err)?,
        "groups": dispatch(&d, &caller, "groups_get", &json!({})).await.map_err(err)?,
        "studios": crate::studio::studios::list(&d.store).map_err(err)?,
        "paused": paused,
        "paused_by": if paused { d.store.get("paused_by").map_err(err)? } else { None },
        "agents": agents["agents"],
        "devices": devices,
        "messages": msgs,
        "recent_from": recent_from,
        "cursor": cursor,
        "full": q.since == 0,
    })))
}

#[derive(Deserialize)]
struct HistoryQ {
    /// Messages created before this time (ms).
    before: i64,
    /// Only this agent's conversation (agent@device); all traffic if empty.
    #[serde(default)]
    addr: String,
}

/// Older messages, a page at a time, for scrolling back in a conversation or in Activity.
async fn history(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Query(q): Query<HistoryQ>) -> ApiResult {
    check(&d, &method, &headers)?;
    const PAGE: usize = 100;
    let addr = Some(q.addr.as_str()).filter(|a| !a.is_empty());
    let msgs = d.store.older(q.before, addr, PAGE).map_err(err)?;
    Ok(Json(json!({"messages": msgs, "more": msgs.len() == PAGE})))
}

/// Save the signed-in human's groups of chats: {groups: [{id, name, color, chats}], base}.
async fn groups(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    Ok(Json(dispatch(&d, &caller, "groups_set", &b).await.map_err(err)?))
}

#[derive(Deserialize)]
struct CentralBody {
    #[serde(default)]
    agent: String,
}

/// Choose (or clear) the signed-in human's central AI. Only a human session can: agents
/// have no console sign-in.
async fn central(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<CentralBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    Ok(Json(dispatch(&d, &caller, "central_set", &json!({"agent": b.agent})).await.map_err(err)?))
}

#[derive(Deserialize)]
struct ReadBody {
    ids: Vec<String>,
}

/// Mark messages to humans as read (Done). Synced to every device.
async fn read(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<ReadBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    Ok(Json(dispatch(&d, &caller, "read", &json!({"ids": b.ids})).await.map_err(err)?))
}

/// Signed messages and signing keys (passkeys), for the signed-in person.
async fn sign(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<AdminBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    if !["sign_prepare", "send_signed", "sign_keys", "sign_key_add", "sign_key_approve", "sign_key_rm"].contains(&b.method.as_str()) {
        return Err((StatusCode::BAD_REQUEST, "unknown method".into()));
    }
    Ok(Json(dispatch(&d, &caller, &b.method, &b.params).await.map_err(err)?))
}

#[derive(Deserialize)]
struct WorkQuery {
    agent: String,
}

/// What an agent is doing right now (the Work tab of a chat).
async fn work(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Query(q): Query<WorkQuery>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    Ok(Json(dispatch(&d, &caller, "work", &json!({"agent": q.agent})).await.map_err(err)?))
}

/// "Needs you" messages the person dealt with (Done). Synced to every device.
async fn resolve(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<ReadBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    Ok(Json(dispatch(&d, &caller, "resolve", &json!({"ids": b.ids})).await.map_err(err)?))
}

/// An answer, or a question, from an ask's card in "Needs you".
async fn answer(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    let mut p = json!({});
    for k in ["ask", "kind", "choice", "verdict", "text", "rp_id"] {
        if let Some(v) = b.get(k).and_then(|v| v.as_str()) {
            p[k] = json!(v);
        }
    }
    if let Some(v) = b.get("sign").and_then(|v| v.as_bool()) {
        p["sign"] = json!(v);
    }
    Ok(Json(dispatch(&d, &caller, "answer", &p).await.map_err(err)?))
}

#[derive(Deserialize)]
struct SendBody {
    to: String,
    text: String,
    #[serde(default)]
    reply_to: Option<String>,
}

async fn send(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<SendBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    let r = dispatch(&d, &caller, "send", &json!({"to": b.to, "text": b.text, "reply_to": b.reply_to})).await.map_err(err)?;
    // Answering a message takes it off everyone's list.
    if let Some(id) = b.reply_to {
        d.human_read(&[id]).await.ok();
    }
    Ok(Json(r))
}

#[derive(Deserialize)]
struct PauseBody {
    paused: bool,
}

async fn pause(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<PauseBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    Ok(Json(dispatch(&d, &caller, "pause", &json!({"paused": b.paused, "all": true})).await.map_err(err)?))
}

#[derive(Deserialize)]
struct QrBody {
    /// The console address as the browser sees it (location.origin).
    origin: String,
}

/// A one-time sign-in link + QR code for the caller, to open the console on a phone.
async fn signin_qr(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<QrBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    let origin = b.origin.trim_end_matches('/');
    let ok_origin = (origin.starts_with("http://") || origin.starts_with("https://"))
        && origin.len() < 200
        && origin.chars().all(|c| c.is_ascii_alphanumeric() || ":/.-[]".contains(c));
    if !ok_origin {
        return Err((StatusCode::BAD_REQUEST, "bad origin".into()));
    }
    let r = dispatch(&d, &caller, "login_code", &json!({})).await.map_err(err)?;
    let url = phone_url(&d, origin, r["code"].as_str().unwrap_or(""));
    Ok(Json(json!({"url": url, "svg": qr_svg(&url).map_err(err)?, "name": r["name"], "expires_in_minutes": 10})))
}

/// The code goes in the fragment: browsers never send it to the server, and the page
/// removes it from the address bar and history as soon as it loads.
pub fn signin_url(origin: &str, code: &str) -> String {
    format!("{}/#signin={code}", origin.trim_end_matches('/'))
}

/// A sign-in link for another device: through the phone relay when the mesh has one
/// (works from anywhere), else on the given origin. `d=` names the laptop that holds the
/// one-time code, so the relay sends the sign-in to it.
pub fn phone_url(d: &Daemon, origin: &str, code: &str) -> String {
    match d.relay_base() {
        Some(base) => format!("{base}/#signin={code}&d={}", d.name),
        None => signin_url(origin, code),
    }
}

pub fn qr_svg(data: &str) -> anyhow::Result<String> {
    let code = qrcode::QrCode::new(data.as_bytes()).map_err(|e| anyhow::anyhow!("QR: {e}"))?;
    Ok(code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(220, 220)
        .dark_color(qrcode::render::svg::Color("#0d0f14"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build())
}

#[derive(Deserialize)]
struct UploadQ {
    to: String,
    name: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    reply_to: Option<String>,
}

/// Streams the upload to disk (no size limit), then sends it as a file.
async fn upload(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Query(q): Query<UploadQ>, body: Body) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    let safe = crate::paths::safe_file_name(&q.name);
    let dir = d.paths.uploads().join(ulid::Ulid::generate().to_string());
    std::fs::create_dir_all(&dir).map_err(|e| err(e.into()))?;
    let path = dir.join(&safe);
    let mut f = tokio::fs::File::create(&path).await.map_err(|e| err(e.into()))?;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| err(anyhow::anyhow!("upload interrupted: {e}")))?;
        f.write_all(&chunk).await.map_err(|e| err(e.into()))?;
    }
    f.flush().await.map_err(|e| err(e.into()))?;
    let r = dispatch(&d, &caller, "send", &json!({"to": q.to, "text": q.text, "files": [path.display().to_string()], "reply_to": q.reply_to}))
        .await
        .map_err(err)?;
    if let Some(id) = q.reply_to {
        d.human_read(&[id]).await.ok();
    }
    Ok(Json(r))
}

#[derive(Deserialize)]
struct FileQ {
    id: String,
    idx: usize,
}

/// Download any file sent in the mesh. If it isn't on this laptop yet, it is fetched
/// peer-to-peer from the laptop that sent it.
async fn file(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Query(q): Query<FileQ>) -> Result<Response, ApiErr> {
    check(&d, &method, &headers)?;
    let (path, name) = d.file_for_console(&q.id, q.idx).await.map_err(|e| (StatusCode::NOT_FOUND, format!("{e:#}")))?;
    let mut f = tokio::fs::File::open(&path).await.map_err(|e| err(e.into()))?;
    let len = f.metadata().await.map(|m| m.len()).unwrap_or(0);
    // Byte ranges: browsers need them to seek in audio/video (Safari won't play video without).
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|r| parse_range(r, len));
    if headers.contains_key(header::RANGE) && range.is_none() && len > 0 {
        return Ok((StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, format!("bytes */{len}"))]).into_response());
    }
    let (start, end) = range.unwrap_or((0, len.saturating_sub(1)));
    let count = if len == 0 { 0 } else { end - start + 1 };
    if start > 0 {
        use tokio::io::AsyncSeekExt;
        f.seek(std::io::SeekFrom::Start(start)).await.map_err(|e| err(e.into()))?;
    }
    use tokio::io::AsyncReadExt;
    let stream = tokio_util::io::ReaderStream::new(f.take(count));
    let safe = name.replace(['"', '\\', '\r', '\n'], "");
    let status = if range.is_some() { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK };
    let content_range = range.map(|(a, b)| format!("bytes {a}-{b}/{len}")).unwrap_or_default();
    let mut res = (
        status,
        [
            (header::CONTENT_TYPE, mime(&name).to_string()),
            (header::CONTENT_LENGTH, count.to_string()),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::CONTENT_DISPOSITION, format!("inline; filename=\"{safe}\"")),
            // Never let a downloaded file run as a page on the console's origin.
            (header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        Body::from_stream(stream),
    )
        .into_response();
    if range.is_some() {
        res.headers_mut().insert(header::CONTENT_RANGE, content_range.parse().map_err(|e: header::InvalidHeaderValue| err(e.into()))?);
    }
    Ok(res)
}

/// One byte range from a Range header ("bytes=a-b", "bytes=a-", "bytes=-n"), clamped to the file.
pub(crate) fn parse_range(h: &str, len: u64) -> Option<(u64, u64)> {
    let spec = h.trim().strip_prefix("bytes=")?.split(',').next()?.trim();
    let (a, b) = spec.split_once('-')?;
    if len == 0 {
        return None;
    }
    let (start, end) = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return None;
        }
        (len.saturating_sub(n), len - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end = if b.is_empty() { len - 1 } else { b.parse::<u64>().ok()?.min(len - 1) };
        (start, end)
    };
    (start <= end && start < len).then_some((start, end))
}

fn mime(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "pdf" => "application/pdf",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "zip" => "application/zip",
        // Text-like files (including html/svg, so they can't run as pages) are shown as plain text.
        "txt" | "md" | "log" | "csv" | "json" | "rs" | "ts" | "js" | "py" | "toml" | "yaml" | "yml" | "html" | "svg" | "xml"
        | "sh" | "diff" | "patch" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn manifest() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/manifest+json")],
        r##"{"name":"Starling","short_name":"Starling","display":"standalone","background_color":"#0b0d12","theme_color":"#0b0d12","start_url":"./","scope":"./","icons":[{"src":"icon.png","sizes":"180x180","type":"image/png"}],"share_target":{"action":"share-target","method":"POST","enctype":"multipart/form-data","params":{"title":"title","text":"text","url":"url","files":[{"name":"files","accept":["*/*"]}]}}}"##,
    )
}

// ---------------------------------------------------------------------------
// Setup screen: set up this laptop from the console (admin sessions only).
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct AdminBody {
    method: String,
    #[serde(default)]
    params: Value,
}

fn origin_ok(origin: &str) -> bool {
    (origin.starts_with("http://") || origin.starts_with("https://"))
        && origin.len() < 200
        && origin.chars().all(|c| c.is_ascii_alphanumeric() || ":/.-[]".contains(c))
}

async fn admin(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<AdminBody>) -> ApiResult {
    let (_, admin) = who(&d, &method, &headers)?;
    if !admin {
        return Err((StatusCode::FORBIDDEN, "only this laptop's owner can change its setup (run `starling open` on it)".into()));
    }
    let p = &b.params;
    let owner = Caller::Owner;
    let run = |m: &'static str, p: Value| {
        let d = d.clone();
        async move { dispatch(&d, &Caller::Owner, m, &p).await.map_err(err) }
    };
    let out = match b.method.as_str() {
        "overview" => {
            let st = tokio::task::spawn_blocking(crate::claude::status).await.map_err(|e| err(e.into()))?;
            let humans = dispatch(&d, &owner, "human_ls", &json!({})).await.map_err(err)?;
            json!({
                "device": d.name,
                "agents": run("local_agents", json!({})).await?,
                "humans": humans,
                "laptop_human": d.store.get("laptop_human").map_err(err)?,
                "claude": {"installed": st.claude.is_some(), "mcp": st.mcp, "hooks": st.hooks},
                "relay": run("relay_status", json!({})).await?,
                "default_relay": crate::proto::default_relay(),
                "team_trust": d.team_trust(),
                "full_access": d.full_access(),
                "work_share": d.work_share(),
            })
        }
        "agent_add" => run("agent_add", p.clone()).await?,
        "agent_set" => run("agent_set", p.clone()).await?,
        "trust_set" => run("trust_set", p.clone()).await?,
        "full_access_set" => run("full_access_set", p.clone()).await?,
        "work_share_set" => run("work_share_set", p.clone()).await?,
        "agent_rm" => run("agent_rm", p.clone()).await?,
        "human_add" | "human_link" => {
            let name = p["name"].as_str().unwrap_or("").trim().to_lowercase();
            if b.method == "human_add" {
                // The token isn't shown: people sign in with the one-time link instead.
                run("human_add", json!({"name": name})).await?;
            }
            let origin = p["origin"].as_str().unwrap_or("").trim_end_matches('/').to_string();
            if !origin_ok(&origin) {
                return Err((StatusCode::BAD_REQUEST, "bad origin".into()));
            }
            let code = d.login_code(&name, false);
            let url = phone_url(&d, &origin, &code);
            json!({"name": name, "url": url, "svg": qr_svg(&url).map_err(err)?, "expires_in_minutes": 10})
        }
        "human_rm" => run("human_rm", p.clone()).await?,
        "invite" => run("invite", json!({})).await?,
        "relay_set" => run("relay_set", p.clone()).await?,
        "join" => run("join", p.clone()).await?,
        "revoke" => run("revoke", p.clone()).await?,
        "claude_connect" => {
            let exe = std::env::current_exe().map_err(|e| err(e.into()))?;
            let default_home = crate::paths::home_dir().map(|h| h.join(".starling")).ok();
            let home = (Some(&d.paths.root) != default_home.as_ref()).then(|| d.paths.root.clone());
            let path = tokio::task::spawn_blocking(move || crate::claude::connect(&exe, home.as_deref()))
                .await
                .map_err(|e| err(e.into()))?
                .map_err(err)?;
            d.store.set("claude_path", &path.display().to_string()).map_err(err)?;
            json!("connected")
        }
        "claude_disconnect" => {
            tokio::task::spawn_blocking(crate::claude::disconnect).await.map_err(|e| err(e.into()))?.map_err(err)?;
            json!("disconnected")
        }
        other => return Err((StatusCode::BAD_REQUEST, format!("unknown setup action {other}"))),
    };
    Ok(Json(out))
}

// ---------------------------------------------------------------------------
// Phone notifications (Web Push). The service worker is served from the console's own
// folder, so on the relay its scope is /m/<mesh>/ and on a laptop it's /.
// ---------------------------------------------------------------------------

async fn service_worker() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], SW)
}

/// The VAPID key to subscribe with, this person's settings, and their phones.
async fn push_get(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    let me = human_of(&caller);
    let key = d.vapid_current().await.map_err(err)?;
    let prefs = d.store.push_prefs(&me).map_err(err)?;
    let subs: Vec<String> = d.store.push_subs(Some(&me)).map_err(err)?.into_iter().filter(|s| !s.revoked).map(|s| s.endpoint).collect();
    Ok(Json(json!({"key": key.public, "prefs": prefs, "endpoints": subs})))
}

#[derive(Deserialize)]
struct SubBody {
    endpoint: String,
    keys: SubKeys,
    key: String,
}
#[derive(Deserialize)]
struct SubKeys {
    p256dh: String,
    auth: String,
}

async fn push_subscribe(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<SubBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    let me = human_of(&caller);
    d.push_subscribe(&me, &b.endpoint, &b.keys.p256dh, &b.keys.auth, &b.key).await.map_err(err)?;
    info!("console: {me} turned on notifications on a device");
    Ok(Json(json!("ok")))
}

#[derive(Deserialize)]
struct EndpointBody {
    endpoint: String,
}

async fn push_unsubscribe(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<EndpointBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    let me = human_of(&caller);
    // Only your own phones.
    if d.store.push_subs(Some(&me)).map_err(err)?.iter().any(|s| s.endpoint == b.endpoint) {
        d.push_unsubscribe(&b.endpoint).await.map_err(err)?;
    }
    Ok(Json(json!("ok")))
}

#[derive(Deserialize)]
struct PrefsBody {
    enabled: bool,
    mode: String,
    hide_text: bool,
}

async fn push_prefs(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<PrefsBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    let me = human_of(&caller);
    d.set_push_prefs(crate::proto::PushPrefs { human: me, enabled: b.enabled, mode: b.mode, hide_text: b.hide_text, updated_at: 0 })
        .await
        .map_err(err)?;
    Ok(Json(json!("saved")))
}

async fn push_test(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    let me = human_of(&caller);
    let env = crate::proto::Envelope {
        v: 1,
        id: "test".into(),
        from: format!("starling@{}", d.name),
        to: format!("{me}@{}", d.name),
        body: String::new(),
        attachments: vec![],
        reply_to: None,
        hops: 0,
        trust: "agent".into(),
        created_at: now_ms(),
        auto: false,
        end: false,
        needs_you: false,
        sig: None,
        fwd: None,
        via: None,
        ask: None,
        answer: None,
    };
    let n = d.push_to_human(&me, &env, Some("Notifications work. You'll get one when an agent needs you.")).await.map_err(err)?;
    Ok(Json(json!({"sent": n})))
}

// ---------------------------------------------------------------------------
// Share to Starling: other apps' Share menus (an Apple Shortcut, or a script) send here
// with a share key. A key only sends messages as its human, each marked
// via="share key: <device>" so agents know it didn't come from the console, and it is
// capped in size and rate. Keys are made and removed in the console (synced as hashes).
// ---------------------------------------------------------------------------

const SHARE_MAX_BYTES: usize = 500 * 1024 * 1024;
const SHARE_MAX_FILES: usize = 20;
const SHARE_PER_MIN: usize = 20;
const SHARE_PER_DAY: usize = 300;

/// Make, list or remove share keys (the signed-in person's own).
async fn share_keys(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<AdminBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    if !["share_keys", "share_key_new", "share_key_rm"].contains(&b.method.as_str()) {
        return Err((StatusCode::BAD_REQUEST, "unknown method".into()));
    }
    Ok(Json(dispatch(&d, &caller, &b.method, &b.params).await.map_err(err)?))
}

fn share_caller(d: &Daemon, headers: &HeaderMap) -> Result<crate::proto::ShareKey, ApiErr> {
    let unauth = || (StatusCode::UNAUTHORIZED, "This share key isn't recognised (it may have been removed). Make a new one in Starling: your name, then Share from other apps.".to_string());
    let tok = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| t.starts_with("starling-share-"))
        .ok_or_else(unauth)?;
    let k = d.store.share_key(&hash_token(tok)).map_err(err)?.ok_or_else(unauth)?;
    if !d.is_human(&k.human) {
        return Err(unauth());
    }
    Ok(k)
}

/// At most SHARE_PER_MIN shares a minute and SHARE_PER_DAY a day per key (per laptop).
fn share_rate(hash: &str) -> Result<(), ApiErr> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static HITS: OnceLock<Mutex<HashMap<String, Vec<i64>>>> = OnceLock::new();
    let now = now_ms();
    let mut m = HITS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.retain(|_, v| {
        v.retain(|t| now - t < 86_400_000);
        !v.is_empty()
    });
    let v = m.entry(hash.to_string()).or_default();
    if v.iter().filter(|t| now - **t < 60_000).count() >= SHARE_PER_MIN {
        return Err((StatusCode::TOO_MANY_REQUESTS, format!("Too many shares: at most {SHARE_PER_MIN} a minute. Try again in a minute.")));
    }
    if v.len() >= SHARE_PER_DAY {
        return Err((StatusCode::TOO_MANY_REQUESTS, format!("Too many shares today (at most {SHARE_PER_DAY} a day for one share key).")));
    }
    v.push(now);
    Ok(())
}

/// Every agent in the mesh, the person's central AI first.
fn share_agent_list(d: &Daemon, human: &str) -> (Vec<String>, Option<String>) {
    let mut all: Vec<String> = d.store.agents().unwrap_or_default().into_iter().map(|a| format!("{}@{}", a.name, d.name)).collect();
    all.extend(d.store.remote_agents().unwrap_or_default().into_iter().map(|r| r.addr));
    all.sort();
    all.dedup();
    let central = d.store.central(human).ok().flatten();
    if let Some(c) = &central {
        all.retain(|a| a != c);
        all.insert(0, c.clone());
    }
    (all, central)
}

/// Errors as JSON {"message"} too: the Shortcut shows `message` whatever happened.
fn share_reply(r: ApiResult) -> Response {
    match r {
        Ok(j) => j.into_response(),
        Err((code, msg)) => (code, Json(json!({"error": msg, "message": msg}))).into_response(),
    }
}

/// The agents a share can go to (for the Shortcut's list).
async fn share_agents(State(d): State<Arc<Daemon>>, headers: HeaderMap) -> Response {
    let r = share_caller(&d, &headers).map(|k| {
        let (agents, central) = share_agent_list(&d, &k.human);
        info!("share: agent list for {} ({}), {} agents", k.human, k.label, agents.len());
        Json(json!({"agents": agents, "default": central, "human": k.human}))
    });
    if let Err((code, msg)) = &r {
        warn!("share: agent list refused ({code}): {msg} [{}]", share_client(&headers));
    }
    share_reply(r)
}

/// For the log: which app called, and whether a key was given at all (never the key).
fn share_client(headers: &HeaderMap) -> String {
    let ua: String = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("?").chars().take(60).collect();
    let auth = match headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        None => "no key",
        Some(v) if v.starts_with("Bearer starling-share-") => "a share key",
        Some(v) if v.trim().is_empty() || v.trim() == "Bearer" => "an empty key",
        Some(_) => "something that isn't a share key",
    };
    format!("{auth}, {ua}")
}

/// Where a share goes: an agent@device address, a bare agent name (looked up across the
/// mesh), a human's name, or nothing for the person's central AI.
fn share_target(d: &Daemon, human: &str, to: &str) -> Result<String, ApiErr> {
    let bad = |m: String| (StatusCode::BAD_REQUEST, m);
    let to = to.split_whitespace().next().unwrap_or("").trim();
    if to.is_empty() || to == "default" {
        return d
            .store
            .central(human)
            .ok()
            .flatten()
            .ok_or_else(|| bad("Pick an agent to send to (you haven't chosen a central AI in Starling).".into()));
    }
    if to.contains('@') || d.is_human(to) {
        return Ok(to.to_string());
    }
    let (all, _) = share_agent_list(d, human);
    let hits: Vec<&String> = all.iter().filter(|a| a.split('@').next() == Some(to)).collect();
    match hits.as_slice() {
        [one] => Ok(one.to_string()),
        [] => Err(bad(format!("No agent called {to:?} in your Starling."))),
        _ => Err(bad(format!("More than one agent is called {to:?}: use agent@device."))),
    }
}

fn is_url(t: &str) -> bool {
    let t = t.trim();
    (t.starts_with("http://") || t.starts_with("https://")) && !t.contains(char::is_whitespace)
}

/// Receive a share: multipart form fields `to`, `note`, `text` (also `url`, `title`) and
/// files; or JSON {to, note, text}. Sent as the key's human, via="share key: <label>".
async fn share(State(d): State<Arc<Daemon>>, headers: HeaderMap, req: axum::extract::Request) -> Response {
    let ct: String = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("none").chars().take(40).collect();
    let client = share_client(&headers);
    let r = share_in(d, headers, req).await;
    if let Err((code, msg)) = &r {
        warn!("share refused ({code}): {msg} [{client}, body {ct}]");
    }
    share_reply(r)
}

async fn share_in(d: Arc<Daemon>, headers: HeaderMap, req: axum::extract::Request) -> ApiResult {
    use axum::extract::FromRequest;
    let key = share_caller(&d, &headers)?;
    share_rate(&key.hash)?;
    let bad = |m: String| (StatusCode::BAD_REQUEST, m);
    let ct = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    let (mut to, mut note, mut title) = (String::new(), String::new(), String::new());
    let mut texts: Vec<String> = Vec::new();
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    let dir = d.paths.uploads().join(ulid::Ulid::generate().to_string());
    let cleanup = |dir: &std::path::Path| {
        let _ = std::fs::remove_dir_all(dir);
    };
    if ct.starts_with("multipart/form-data") {
        let mut mp = axum::extract::Multipart::from_request(req, &()).await.map_err(|e| bad(e.body_text()))?;
        let mut total = 0usize;
        loop {
            let field = match mp.next_field().await {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(e) => {
                    cleanup(&dir);
                    return Err(bad(format!("couldn't read the share: {}", e.body_text())));
                }
            };
            let name = field.name().unwrap_or("").to_string();
            if let Some(fname) = field.file_name().map(str::to_string).filter(|_| !["to", "note", "text", "url", "title"].contains(&name.as_str())) {
                if files.len() >= SHARE_MAX_FILES {
                    cleanup(&dir);
                    return Err(bad(format!("Too many files: at most {SHARE_MAX_FILES} in one share.")));
                }
                std::fs::create_dir_all(&dir).map_err(|e| err(e.into()))?;
                let mut safe = crate::paths::safe_file_name(&fname);
                if safe.is_empty() {
                    safe = format!("shared-{}", files.len() + 1);
                }
                if files.iter().any(|f| f.file_name().and_then(|n| n.to_str()) == Some(safe.as_str())) {
                    safe = format!("{}-{safe}", files.len() + 1);
                }
                let path = dir.join(&safe);
                let mut f = tokio::fs::File::create(&path).await.map_err(|e| err(e.into()))?;
                let mut field = field;
                loop {
                    match field.chunk().await {
                        Ok(Some(chunk)) => {
                            total += chunk.len();
                            if total > SHARE_MAX_BYTES {
                                drop(f);
                                cleanup(&dir);
                                return Err((StatusCode::PAYLOAD_TOO_LARGE, format!("Too big: at most {} MB in one share.", SHARE_MAX_BYTES >> 20)));
                            }
                            f.write_all(&chunk).await.map_err(|e| err(e.into()))?;
                        }
                        Ok(None) => break,
                        Err(e) => {
                            drop(f);
                            cleanup(&dir);
                            return Err(bad(format!("upload interrupted: {}", e.body_text())));
                        }
                    }
                }
                f.flush().await.map_err(|e| err(e.into()))?;
                files.push(path);
            } else {
                let mut field = field;
                let mut raw: Vec<u8> = Vec::new();
                while let Some(chunk) = field.chunk().await.map_err(|e| bad(e.body_text()))? {
                    raw.extend_from_slice(&chunk);
                    if raw.len() > 1 << 20 {
                        cleanup(&dir);
                        return Err(bad(format!("The {name:?} field is too long: send long text as a file.")));
                    }
                }
                let v = String::from_utf8_lossy(&raw).into_owned();
                match name.as_str() {
                    "to" => to = v,
                    "note" => note = v,
                    "title" => title = v,
                    "text" | "url" => texts.push(v),
                    _ => {}
                }
            }
        }
    } else {
        let bytes = axum::body::to_bytes(req.into_body(), 1 << 20).await.map_err(|_| bad("too big: send files as multipart/form-data".into()))?;
        if ct.starts_with("application/json") || bytes.first() == Some(&b'{') {
            let v: Value = serde_json::from_slice(&bytes).map_err(|_| bad("couldn't read the JSON".into()))?;
            let g = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            (to, note, title) = (g("to"), g("note"), g("title"));
            texts.extend(["text", "url"].iter().map(|k| g(k)));
        } else {
            // A form without files (Apple Shortcuts sends these URL-encoded).
            for (k, v) in form_decode(&bytes) {
                match k.as_str() {
                    "to" => to = v,
                    "note" => note = v,
                    "title" => title = v,
                    "text" | "url" => texts.push(v),
                    _ => {}
                }
            }
        }
    }
    let mut texts: Vec<String> = texts.into_iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
    texts.dedup();
    // An app that shares one thing as both text and a file: keep the text.
    if files.len() == 1 && !texts.is_empty() {
        let f = &files[0];
        let ext = f.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let same_text = ext == "txt" && std::fs::read_to_string(f).map(|c| texts.contains(&c.trim().to_string())).unwrap_or(false);
        let page = ["html", "htm", "webarchive"].contains(&ext.as_str()) && texts.iter().any(|t| is_url(t));
        if same_text || page {
            files.clear();
            cleanup(&dir);
        }
    }
    let note: String = note.trim().chars().take(4000).collect();
    let links: Vec<String> = texts.iter().flat_map(|t| crate::mind::links_in(t)).take(5).collect();
    let mind_note = note.clone();
    let title = title.trim();
    let mut parts: Vec<String> = Vec::new();
    if !note.is_empty() {
        parts.push(note);
    }
    if !title.is_empty() && !texts.iter().any(|t| t.contains(title)) {
        parts.push(title.to_string());
    }
    parts.extend(texts);
    let mut body = parts.join("\n\n");
    // Very long text goes as a file instead.
    if body.len() > crate::proto::MAX_BODY - 1024 {
        std::fs::create_dir_all(&dir).map_err(|e| err(e.into()))?;
        let path = dir.join("shared-text.txt");
        std::fs::write(&path, &body).map_err(|e| err(e.into()))?;
        files.push(path);
        body = "Shared a long text (attached).".to_string();
    }
    if body.is_empty() && files.is_empty() {
        cleanup(&dir);
        return Err(bad("Nothing to share.".into()));
    }
    let target = match share_target(&d, &key.human, &to) {
        Ok(t) => t,
        Err(e) => {
            cleanup(&dir);
            return Err(e);
        }
    };
    // Starling Mind: each shared link becomes a card (or finds the card it already has).
    let mut cards: Vec<(String, bool, String)> = Vec::new();
    for u in &links {
        match crate::mind::add(&d, &key.human, &json!({"url": u, "note": mind_note})).await {
            Ok((it, created)) => cards.push((it.id, created, it.status)),
            Err(e) => warn!("mind: couldn't save a shared link: {e:#}"),
        }
    }
    if !cards.is_empty() && body.len() < crate::proto::MAX_BODY - 2048 {
        let ids: Vec<&str> = cards.iter().map(|c| c.0.as_str()).collect();
        let fresh = cards.iter().any(|c| c.1 || c.2 == "new" || c.2 == "failed");
        body.push_str(&format!(
            "\n\n[Starling Mind card {}{}]",
            ids.join(", "),
            if fresh {
                ": read the post and fill the card in with mind_update (title, summary, key_points, mentions, tags, useful_for, verdict, then status=ready); attach any resource it offers (skill file, prompt, repo, link) with mind_attach"
            } else {
                ": already saved and filled in, see mind_get"
            }
        ));
    }
    let flags = crate::daemon::SendFlags { via: Some(format!("share key: {}", key.label)), ..Default::default() };
    let n = files.len();
    let m = match d.send_ex(&key.human, true, &target, &body, None, files, flags).await {
        Ok(m) => m,
        Err(e) => {
            cleanup(&dir);
            return Err(err(e));
        }
    };
    for (id, created, _) in &cards {
        if *created {
            crate::mind::link_msg(&d, id, &m.env.id).await;
        }
    }
    let short = m.env.to.split('@').next().unwrap_or("").to_string();
    info!("share from {} ({}) to {} ({n} file(s))", key.human, key.label, m.env.to);
    Ok(Json(json!({"id": m.env.id, "to": m.env.to, "message": format!("Sent to {short}")})))
}

/// application/x-www-form-urlencoded pairs.
fn form_decode(b: &[u8]) -> Vec<(String, String)> {
    fn hex(c: u8) -> Option<u8> {
        (c as char).to_digit(16).map(|d| d as u8)
    }
    fn dec(s: &[u8]) -> String {
        let mut out = Vec::with_capacity(s.len());
        let mut i = 0;
        while i < s.len() {
            match s[i] {
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                b'%' if i + 2 < s.len() && hex(s[i + 1]).is_some() && hex(s[i + 2]).is_some() => {
                    out.push(hex(s[i + 1]).unwrap_or(0) * 16 + hex(s[i + 2]).unwrap_or(0));
                    i += 3;
                }
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    b.split(|c| *c == b'&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.iter().position(|c| *c == b'=') {
            Some(i) => (dec(&p[..i]), dec(&p[i + 1..])),
            None => (dec(p), String::new()),
        })
        .collect()
}

#[cfg(test)]
mod share_tests {
    #[test]
    fn form_decoding() {
        let v = super::form_decode(b"to=luffy%40mac&note=look+at+this&text=https%3A%2F%2Fwww.instagram.com%2Freel%2Fx%2F%3Figsh%3D1&bad=%zz%4");
        assert_eq!(v[0], ("to".into(), "luffy@mac".into()));
        assert_eq!(v[1], ("note".into(), "look at this".into()));
        assert_eq!(v[2].1, "https://www.instagram.com/reel/x/?igsh=1");
        assert_eq!(v[3].1, "%zz%4");
    }
}

// ---------------------------------------------------------------------------
// Starling Mind: the library screen
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct MindQ {
    #[serde(default)]
    q: String,
    #[serde(default)]
    useful_for: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    limit: Option<u64>,
}

/// Search (or list newest first), plus the filters in use.
async fn mind_get(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Query(q): Query<MindQ>) -> ApiResult {
    check(&d, &method, &headers)?;
    let p = json!({"query": q.q, "useful_for": q.useful_for, "source": q.source, "tag": q.tag, "status": q.status, "limit": q.limit.unwrap_or(200)});
    let mut r = crate::mind::search(&d, &p).map_err(err)?;
    r["facets"] = crate::mind::facets(&d).map_err(err)?;
    Ok(Json(r))
}

/// The work queue: {method: queue_list|queue_add|queue_update|queue_move|queue_start|queue_rm, params}.
async fn queue_post(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<AdminBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    if !["queue_list", "queue_add", "queue_update", "queue_move", "queue_start", "queue_rm"].contains(&b.method.as_str()) {
        return Err((StatusCode::BAD_REQUEST, "unknown method".into()));
    }
    Ok(Json(dispatch(&d, &caller, &b.method, &b.params).await.map_err(err)?))
}

#[derive(Deserialize)]
struct StudioFileQ {
    project: String,
    file: String,
}

/// A file listed in the studio map, streamed from the laptop that has it.
async fn studio_file(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Query(q): Query<StudioFileQ>) -> Result<Response, ApiErr> {
    check(&d, &method, &headers)?;
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (h, body) = d.studio_file(&q.project, &q.file, range).await.map_err(|e| {
        let m = format!("{e:#}");
        (if m == "bad range" { StatusCode::RANGE_NOT_SATISFIABLE } else { StatusCode::NOT_FOUND }, m)
    })?;
    let safe: String = h.name.chars().filter(|c| c.is_ascii() && !c.is_control() && !"\"\\".contains(*c)).collect();
    let mut res = (
        if h.partial { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK },
        [
            (header::CONTENT_TYPE, mime(&h.name).to_string()),
            (header::CONTENT_LENGTH, h.count.to_string()),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::CACHE_CONTROL, "no-cache".to_string()),
            (header::CONTENT_DISPOSITION, format!("inline; filename=\"{safe}\"")),
            // Never let a file run as a page on the console's origin.
            (header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        Body::from_stream(tokio_util::io::ReaderStream::new(body)),
    )
        .into_response();
    if h.partial {
        let r = format!("bytes {}-{}/{}", h.start, h.start + h.count - 1, h.size);
        res.headers_mut().insert(header::CONTENT_RANGE, r.parse().map_err(|e: header::InvalidHeaderValue| err(e.into()))?);
    }
    Ok(res)
}

/// Ask for a change to the studio (Move to history, Bring back).
async fn studio_request(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(p): Json<Value>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    Ok(Json(dispatch(&d, &caller, "studio_request", &p).await.map_err(err)?))
}

#[derive(Deserialize)]
struct StudioQ {
    #[serde(default)]
    studio: String,
}

/// One studio's map: the pushed one, or ?studio=<id>.
async fn studio_get(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Query(q): Query<StudioQ>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    Ok(Json(dispatch(&d, &caller, "studio_get", &json!({"studio": q.studio})).await.map_err(err)?))
}

/// Make, rename or delete a studio, or choose its agents: {method: studio_set|studio_delete, params}.
async fn studios_post(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<AdminBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    if !["studio_set", "studio_delete"].contains(&b.method.as_str()) {
        return Err((StatusCode::BAD_REQUEST, "unknown method".into()));
    }
    Ok(Json(dispatch(&d, &caller, &b.method, &b.params).await.map_err(err)?))
}

/// One card in full, or a change: {method: mind_get|mind_add|mind_update|mind_attach|mind_rm, params}.
async fn mind_post(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Json(b): Json<AdminBody>) -> ApiResult {
    let caller = check(&d, &method, &headers)?;
    if !["mind_get", "mind_add", "mind_update", "mind_attach", "mind_rm"].contains(&b.method.as_str()) {
        return Err((StatusCode::BAD_REQUEST, "unknown method".into()));
    }
    Ok(Json(dispatch(&d, &caller, &b.method, &b.params).await.map_err(err)?))
}

#[derive(Deserialize)]
struct MindFileQ {
    id: String,
    /// A resource's index, or "thumb" for the card's picture.
    r: String,
}

/// A file attached to a card (or its thumbnail), when it is on this laptop.
async fn mind_file(State(d): State<Arc<Daemon>>, method: Method, headers: HeaderMap, Query(q): Query<MindFileQ>) -> Result<Response, ApiErr> {
    check(&d, &method, &headers)?;
    let nf = |m: &str| (StatusCode::NOT_FOUND, m.to_string());
    let it = d.store.mind_get(&q.id).map_err(err)?.filter(|i| !i.deleted).ok_or_else(|| nf("no such card"))?;
    let path = if q.r == "thumb" {
        it.thumbnail.clone()
    } else {
        let i: usize = q.r.parse().map_err(|_| nf("no such file"))?;
        let r = it.resources.get(i).ok_or_else(|| nf("no such file"))?;
        if !r.device.is_empty() && r.device != d.name {
            return Err(nf(&format!("this file is on {}", r.device)));
        }
        r.file.clone()
    };
    // Only files Mind keeps (its folder, or the inbox and uploads a share came through).
    let p = std::path::Path::new(&path).canonicalize().map_err(|_| nf("file not on this laptop"))?;
    let root = d.paths.root.canonicalize().unwrap_or(d.paths.root.clone());
    if !["mind", "inbox", "uploads"].iter().any(|s| p.starts_with(root.join(s))) {
        return Err(nf("file not on this laptop"));
    }
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
    let bytes = tokio::fs::read(&p).await.map_err(|e| err(e.into()))?;
    let safe = name.replace(['"', '\\', '\r', '\n'], "");
    Ok((
        [
            (header::CONTENT_TYPE, mime(&name).to_string()),
            (header::CONTENT_DISPOSITION, format!("inline; filename=\"{safe}\"")),
            (header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        bytes,
    )
        .into_response())
}
