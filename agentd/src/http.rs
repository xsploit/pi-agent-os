//! Local web front end (chat UI, live events, approvals) + MCP adapter.
//! Binds to 127.0.0.1. Auth: the web token (readable by group agentctl), a paired phone's key
//! (devices.rs), or a Tailscale identity header when `tailscale serve` proxies an allowed login.
//! The Tailscale socket may also carry Tailscale Funnel traffic from the open internet: there
//! only a key counts, never an identity header, and the coding-engine endpoints do not exist.
use crate::broker::{Broker, Caller};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_stream::wrappers::BroadcastStream;

/// noVNC files come from this root-owned package directory, never from the
/// agent-owned websockify on 6080: they run on the origin that holds the human's
/// token, so agent-controlled script there could approve its own actions.
const NOVNC: &str = "/usr/share/novnc";
/// The agent's own desktop, and the isolated browser's screen (root only, see browser.nft).
const DESKTOP_VNC: &str = "127.0.0.1:5901";
const BROWSER_VNC: &str = "127.0.0.1:5902";

const UI: &str = include_str!("../web/index.html");
/// Fish Audio agent client with LiveKit (Apache-2.0), loaded only when a voice call starts.
const VOICE_SDK: &str = include_str!("../web/vendor/fish-agent-client.js");
/// Shows the phone notifications the Pi pushes (push.rs); served plain, it holds nothing secret.
const SERVICE_WORKER: &str = include_str!("../web/sw.js");
const ICON_192: &[u8] = include_bytes!("../web/icon-192.png");
const ICON_512: &[u8] = include_bytes!("../web/icon-512.png");
/// The white T Android shows in the status bar for a notification.
const BADGE: &[u8] = include_bytes!("../web/badge.png");
/// The raspberry character: one picture per mood, shown when no other face is chosen.
const MASCOT: &[(&str, &[u8])] = &[("idle", include_bytes!("../web/mascot/idle.png")), ("working", include_bytes!("../web/mascot/working.png")),
    ("asking", include_bytes!("../web/mascot/asking.png")), ("sleeping", include_bytes!("../web/mascot/sleeping.png")),
    ("thinking", include_bytes!("../web/mascot/thinking.png")), ("happy", include_bytes!("../web/mascot/happy.png")),
    ("searching", include_bytes!("../web/mascot/searching.png"))];
async fn mascot(axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    match MASCOT.iter().find(|(n, _)| format!("{n}.png") == name) { Some((_, data)) => png(data), None => StatusCode::NOT_FOUND.into_response() }
}

fn bearer(h: &HeaderMap) -> String {
    h.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("").to_string()
}

#[derive(Clone)]
pub struct Web { b: Arc<Broker>, trust_tailscale: bool }

/// Constant-time token comparison.
pub(crate) fn token_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The Tailscale identity comes with every request from the human's browser, also ones another
/// website starts. Those name their own origin; only our own page may use the identity.
fn same_site(h: &HeaderMap) -> bool {
    let get = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    // tailscale serve replaces Host for a socket and puts the real one here (always its own value)
    let own = match get("x-forwarded-host") { "" => get("host"), f => f };
    let origin_ok = match get("origin") { "" => true, o => o.split_once("://").map(|(_, host)| host == own).unwrap_or(false) };
    origin_ok && ["", "same-origin", "none"].contains(&get("sec-fetch-site"))
}

/// This device is on the human's tailnet, so Tailscale names the human for its own programs too,
/// the agent's included. They never count as the human. (tailnet.nft also keeps them off it.)
/// An address belongs to this device when a socket can be bound to it.
fn from_this_device(h: &HeaderMap) -> bool {
    let from = h.get("x-forwarded-for").and_then(|v| v.to_str().ok()).unwrap_or("").split(',').next_back().unwrap_or("").trim();
    match from.parse::<std::net::IpAddr>() { Ok(ip) => std::net::UdpSocket::bind((ip, 0)).is_ok(), Err(_) => true }
}

fn human(w: &Web, h: &HeaderMap, query_token: Option<&str>) -> Option<Caller> {
    let b = &w.b;
    let t = bearer(h);
    if (!t.is_empty() && token_eq(&t, &b.web_token)) || query_token.map(|q| token_eq(q, &b.web_token)).unwrap_or(false) { return Some(Caller::Human("web".into())); }
    // a paired phone (a key is not sent by other websites, so no same-site check is needed)
    if let Some(name) = [t.as_str(), query_token.unwrap_or("")].into_iter().find_map(|k| b.device_for(k)) { return Some(Caller::Human(format!("device:{name}"))); }
    // from the open internet through Funnel: nobody is anybody without a key
    if h.contains_key("tailscale-funnel-request") { return None; }
    // tailscale serve adds these headers; trusted only on the root-only unix
    // socket that tailscaled proxies to (a local process could forge them on TCP)
    if !w.trust_tailscale || !same_site(h) || from_this_device(h) { return None; }
    if let Some(login) = h.get("tailscale-user-login").and_then(|v| v.to_str().ok()) {
        let mut allowed = b.cfg.get("general.tailscale_users").and_then(|v| v.as_array()).map(|a| a.iter().any(|x| x.as_str() == Some(login))).unwrap_or(false);
        #[cfg(test)] { allowed |= b.test_ts_user.lock().unwrap().as_deref() == Some(login); }
        if allowed { return Some(Caller::Human(format!("tailscale:{login}"))); }
    }
    None
}

async fn ui() -> Html<&'static str> { Html(UI) }
async fn voice_sdk() -> Response { ([("content-type", "text/javascript; charset=utf-8"), ("cache-control", "max-age=86400")], VOICE_SDK).into_response() }

async fn rpc(State(w): State<Web>, h: HeaderMap, Json(req): Json<Value>) -> Response {
    let b = w.b.clone();
    let Some(caller) = human(&w, &h, None) else { return (StatusCode::UNAUTHORIZED, "token required").into_response() };
    match b.handle(&caller, req["method"].as_str().unwrap_or(""), req["params"].clone()).await {
        Ok(v) => Json(json!({"result": v})).into_response(),
        Err(e) => Json(json!({"error": format!("{e:#}")})).into_response(),
    }
}

fn query_token(req_query: Option<&str>) -> Option<&str> {
    req_query?.split('&').find_map(|kv| kv.strip_prefix("token="))
}

/// Maps a request path to a noVNC file and content type; None = not servable.
fn novnc_file(path: &str) -> Option<(std::path::PathBuf, &'static str)> {
    let rel = std::path::Path::new(path);
    if path.is_empty() || !rel.components().all(|c| matches!(c, std::path::Component::Normal(_))) { return None; }
    let mime = match rel.extension()?.to_str()? {
        "html" => "text/html; charset=utf-8", "js" => "text/javascript", "css" => "text/css", "json" => "application/json",
        "svg" => "image/svg+xml", "png" => "image/png", "ico" => "image/x-icon", "woff" => "font/woff", "ttf" => "font/ttf",
        "mp3" => "audio/mpeg", "oga" => "audio/ogg",
        _ => return None,
    };
    Some((std::path::Path::new(NOVNC).join(rel), mime))
}

async fn screen_file(Path(path): Path<String>) -> Response {
    let Some((file, mime)) = novnc_file(&path) else { return StatusCode::NOT_FOUND.into_response() };
    match tokio::fs::read(file).await {
        Ok(data) => ([("content-type", mime)], data).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Authenticated bridge from the browser's WebSocket to the agent's VNC server.
async fn screen_ws(State(w): State<Web>, h: HeaderMap, uri: axum::http::Uri, up: WebSocketUpgrade) -> Response {
    if human(&w, &h, query_token(uri.query())).is_none() { return (StatusCode::UNAUTHORIZED, "token required").into_response(); }
    let Ok(vnc) = tokio::net::TcpStream::connect(if uri.query().unwrap_or("").split('&').any(|x| x == "show=browser") { BROWSER_VNC } else { DESKTOP_VNC }).await else { return (StatusCode::BAD_GATEWAY, "agent screen is not running").into_response() };
    up.protocols(["binary"]).on_upgrade(move |ws| bridge(ws, vnc))
}

async fn bridge(ws: WebSocket, vnc: tokio::net::TcpStream) {
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (mut vnc_rx, mut vnc_tx) = vnc.into_split();
    let to_vnc = async {
        while let Some(Ok(m)) = ws_rx.next().await {
            match m {
                Message::Binary(d) => if vnc_tx.write_all(&d).await.is_err() { break },
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    let to_ws = async {
        let mut buf = vec![0u8; 32 * 1024];
        while let Ok(n) = vnc_rx.read(&mut buf).await {
            if n == 0 || ws_tx.send(Message::Binary(buf[..n].to_vec().into())).await.is_err() { break; }
        }
    };
    tokio::select! { _ = to_vnc => {}, _ = to_ws => {} }
}

async fn events(State(w): State<Web>, h: HeaderMap, req: Request) -> Response {
    let b = w.b.clone();
    if human(&w, &h, query_token(req.uri().query())).is_none() { return (StatusCode::UNAUTHORIZED, "token required").into_response(); }
    let stream = BroadcastStream::new(b.events.subscribe()).filter_map(|e| async move {
        e.ok().map(|v| Ok::<_, std::convert::Infallible>(format!("data: {v}\n\n")))
    });
    let mut r = axum::body::Body::from_stream(stream).into_response();
    r.headers_mut().insert("content-type", "text/event-stream".parse().unwrap());
    r.headers_mut().insert("cache-control", "no-cache".parse().unwrap());
    r
}

/// The most model calls one task's coding engine may make.
pub const ENGINE_MODEL_CALLS: u64 = 400;

/// The address a TCP request came from (set by the TCP listener; absent in tests that call the router directly).
pub struct Peer(Option<std::net::SocketAddr>);
impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Peer {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(parts: &mut axum::http::request::Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Peer(parts.extensions.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0)))
    }
}

/// The user and process on this machine that own the other end of a TCP connection, from /proc.
/// None when the connection did not come from this machine (or /proc cannot tell).
fn local_owner(peer: std::net::SocketAddr, listen_port: u16) -> Option<(u32, Vec<i32>)> {
    use std::net::IpAddr;
    let hex4 = |o: [u8; 4]| format!("{:08X}", u32::from_le_bytes(o));
    let v6 = |o: [u8; 16]| o.chunks(4).map(|c| format!("{:08X}", u32::from_le_bytes([c[0], c[1], c[2], c[3]]))).collect::<String>();
    let port = peer.port();
    let (as4, as6) = match peer.ip() {
        IpAddr::V4(ip) => (Some(format!("{}:{port:04X}", hex4(ip.octets()))), format!("{}:{port:04X}", v6(ip.to_ipv6_mapped().octets()))),
        IpAddr::V6(ip) => (ip.to_ipv4_mapped().map(|m| format!("{}:{port:04X}", hex4(m.octets()))), format!("{}:{port:04X}", v6(ip.octets()))),
    };
    // the whole connection: their address and port, and our listening port at the other end
    // (two sockets may share a source port when they go to different places)
    let ours = format!(":{listen_port:04X}");
    let mut found = vec![];
    for (file, want) in [("/proc/net/tcp", as4), ("/proc/net/tcp6", Some(as6))] {
        let (Some(want), Ok(text)) = (want, std::fs::read_to_string(file)) else { continue };
        for line in text.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() > 9 && f[1] == want && f[2].ends_with(&ours) { found.push((f[7].parse::<u32>().ok()?, f[9].to_string())); }
        }
    }
    // exactly one, still open (a closed socket shows inode 0 and no owner)
    let [(uid, inode)] = found.as_slice() else { return None };
    let (uid, inode) = (*uid, inode.clone());
    if inode == "0" { return None; }
    // every process that holds that socket (it can be passed on); the cgroup tells agent-side programs that run as the human
    let target = format!("socket:[{inode}]");
    let pids = std::fs::read_dir("/proc").ok()?.flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok()).filter(|pid| {
        std::fs::read_dir(format!("/proc/{pid}/fd")).map(|fds| fds.flatten().any(|fd| std::fs::read_link(fd.path()).map(|l| l.to_string_lossy() == target).unwrap_or(false))).unwrap_or(false)
    }).collect();
    Some((uid, pids))
}

/// Who may use the engine endpoints. The shared token is for the human's own programs on this device; the
/// agent's programs (and engines it starts) get a token bound to one running task instead.
enum EngineAuth { Shared, Task(String) }
async fn engine_auth(b: &Broker, h: &HeaderMap, peer: Option<std::net::SocketAddr>) -> Result<EngineAuth, Response> {
    // only requests addressed to this device by name: a web page that rebinds a domain to 127.0.0.1 names its own
    let host = h.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    let name = host.rsplit_once(':').map(|(n, p)| if p.chars().all(|c| c.is_ascii_digit()) { n } else { host }).unwrap_or(host);
    if !["127.0.0.1", "localhost", "[::1]"].contains(&name) { return Err((StatusCode::FORBIDDEN, "local requests only").into_response()); }
    let t = bearer(h);
    if let Some(task) = b.engine_task(&t) { return Ok(EngineAuth::Task(task)); }
    if !token_eq(&t, &b.mcp_token) { return Err((StatusCode::UNAUTHORIZED, "token required").into_response()); }
    // the shared token is for the human's own programs: a process we can find, not the agent's user, not in its cgroups
    let Some(peer) = peer else { return Ok(EngineAuth::Shared) }; // in-process tests only; the TCP listener always sets it
    let port = b.cfg.s("general.web_bind").rsplit(':').next().and_then(|p| p.parse::<u16>().ok()).unwrap_or(47800);
    let agent_uid = b.agent_uid;
    let owner = tokio::task::spawn_blocking(move || local_owner(peer, port)).await.ok().flatten();
    if shared_allowed(owner, agent_uid) { Ok(EngineAuth::Shared) }
    else { Err((StatusCode::FORBIDDEN, "the agent's programs use the token of the task that started them").into_response()) }
}
/// The shared token's rule: holder processes we found, not the agent's user, none of them in the agent's cgroups.
fn shared_allowed(owner: Option<(u32, Vec<i32>)>, agent_uid: u32) -> bool {
    matches!(owner, Some((uid, pids)) if uid != agent_uid && !pids.is_empty() && !pids.iter().any(|p| crate::broker::agent_side_pid(*p)))
}

/// Minimal MCP (streamable HTTP, JSON responses) so external agents such as
/// Claude Code or Codex can use the OS tools - still under the same policy.
async fn mcp(State(w): State<Web>, Peer(peer): Peer, h: HeaderMap, Json(req): Json<Value>) -> Response {
    let b = w.b.clone();
    let auth = match engine_auth(&b, &h, peer).await { Ok(a) => a, Err(r) => return r };
    let id = req["id"].clone();
    let method = req["method"].as_str().unwrap_or("");
    if id.is_null() { return StatusCode::ACCEPTED.into_response(); } // notification
    let client = h.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("client").split('/').next().unwrap_or("client").to_string();
    let caller = Caller::Mcp(client);
    let result = match method {
        "initialize" => Ok(json!({"protocolVersion": req["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}}, "serverInfo": {"name": "piagent", "version": crate::VERSION},
            "instructions": "Tools of Tuse. Every call is checked by the OS policy; BLOCKED/DENIED results must not be retried."})),
        "ping" => Ok(json!({})),
        "tools/list" => b.handle(&caller, "tools.list", json!({})).await.map(|v| json!({"tools": v.as_array().cloned().unwrap_or_default().iter()
            .map(|t| json!({"name": t["name"], "description": t["description"], "inputSchema": t["parameters"]})).collect::<Vec<_>>()})),
        "tools/call" => match &auth {
            // an engine's call is its task's call: same taint, receipts, approvals and stop button
            EngineAuth::Task(task) => {
                let name = req["params"]["name"].as_str().unwrap_or("").to_string();
                b.store.log(task, "engine_tool", &json!({"tool": name}));
                b.tool_call(&Caller::Brain, task, &name, req["params"]["arguments"].clone()).await
            }
            EngineAuth::Shared => b.handle(&caller, "tool.call", json!({"name": req["params"]["name"], "args": req["params"]["arguments"]})).await,
        }.map(|v| {
            let mut content = vec![json!({"type": "text", "text": v["text"]})];
            if let Some(img) = v.get("image") { content.push(json!({"type": "image", "mimeType": img["mime"], "data": img["data"]})); }
            json!({"content": content, "isError": v["ok"] == false})
        }),
        _ => Err(anyhow::anyhow!("method not found")),
    };
    Json(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": e.to_string()}}),
    }).into_response()
}

/// Where a sign-in page sends the human's browser back to. Not token-gated: the
/// single-use random `state` in the address is what ties it to the human's request.
async fn oauth_callback(State(w): State<Web>, uri: axum::http::Uri) -> Response {
    let text = match w.b.accounts.finish(&uri.to_string()).await {
        Ok(r) => {
            w.b.emit(json!({"event": "accounts"}));
            if let Some(req) = r["request"].as_str() { w.b.card_done(req, "connected the account on the card"); }
            "Connected.".to_string()
        }
        Err(e) => format!("Not connected: {e:#}"),
    };
    let esc = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let page = format!("<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>Sign-in</title>\
        <body style='font:18px system-ui;background:#111;color:#eee;padding:24px'><p>{esc}</p><p><a style='color:#5aa7ff' href='/'>Back to the chat</a></p>");
    ([("content-type", "text/html; charset=utf-8"), ("content-security-policy", "default-src 'none'; style-src 'unsafe-inline'"), ("x-content-type-options", "nosniff"),
      ("referrer-policy", "no-referrer"), ("cache-control", "no-store")], page).into_response()
}

/// Coding engines (agent user) reach models here with the local MCP token; see relay.rs.
async fn llm_status(State(w): State<Web>, Peer(peer): Peer, h: HeaderMap) -> Response {
    if let Err(r) = engine_auth(&w.b, &h, peer).await { return r; }
    crate::relay::status(&w.b).await
}
async fn llm(State(w): State<Web>, Peer(peer): Peer, Path((family, path)): Path<(String, String)>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    match engine_auth(&w.b, &h, peer).await {
        Err(r) => return r,
        Ok(EngineAuth::Task(task)) => {
            // each model call is on the task's record; a run has a ceiling (the cost of a streamed reply is not visible here)
            let n = w.b.store.one("SELECT count(*) n FROM task_log WHERE task_id=? AND kind='engine_llm'", rusqlite::params![task]).and_then(|r| r["n"].as_u64()).unwrap_or(u64::MAX);
            if n >= ENGINE_MODEL_CALLS { return (StatusCode::TOO_MANY_REQUESTS, format!("this task's coding engine reached its limit of {ENGINE_MODEL_CALLS} model calls")).into_response(); }
            w.b.store.log(&task, "engine_llm", &json!({"family": family, "path": path}));
        }
        Ok(EngineAuth::Shared) => {}
    }
    // the Anthropic client adds /v1 itself, the OpenAI client does not
    crate::relay::forward(&w.b, &family, path.strip_prefix("v1/").unwrap_or(&path), &h, body).await
}

/// A phone trades the code from Settings > Phones for its own key.
async fn pair(State(w): State<Web>, Json(req): Json<Value>) -> Response {
    // one shared brake on guessing, on top of the code's own ten tries
    static RECENT: std::sync::Mutex<Vec<f64>> = std::sync::Mutex::new(Vec::new());
    {
        let mut r = RECENT.lock().unwrap();
        let t = crate::store::now();
        r.retain(|x| t - x < 600.0);
        if r.len() >= 30 { return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": "too many tries; wait ten minutes"}))).into_response(); }
        r.push(t);
    }
    match w.b.pair_finish(req["code"].as_str().unwrap_or(""), req["name"].as_str().unwrap_or("")) {
        Ok(key) => Json(json!({"key": key})).into_response(),
        Err(e) => (StatusCode::FORBIDDEN, Json(json!({"error": format!("{e:#}")}))).into_response(),
    }
}

/// What a phone needs to install the page as an app.
async fn manifest() -> Response {
    ([("content-type", "application/manifest+json")], json!({"name": "Tuse", "short_name": "Tuse", "start_url": "/", "scope": "/", "display": "standalone",
        "background_color": "#111113", "theme_color": "#111113",
        "icons": [{"src": "/icon-192.png", "sizes": "192x192", "type": "image/png", "purpose": "any maskable"}, {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any maskable"}]}).to_string()).into_response()
}
fn png(data: &'static [u8]) -> Response { ([("content-type", "image/png"), ("cache-control", "max-age=86400")], data).into_response() }
/// Ties the Android app to this site, so it opens full screen (written when the app is built).
async fn assetlinks(State(w): State<Web>) -> Response {
    let v: Value = serde_json::from_str(&w.b.setting("assetlinks")).unwrap_or(json!([]));
    ([("content-type", "application/json")], v.to_string()).into_response()
}

/// The Android app (build/android), for phones to install; it holds nothing secret.
async fn apk() -> Response {
    match tokio::fs::read(crate::config::state().join("app/pi-agent.apk")).await {
        Ok(data) => ([("content-type", "application/vnd.android.package-archive"), ("content-disposition", "attachment; filename=\"pi-agent.apk\""), ("cache-control", "no-store")], data).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "the app has not been built for this Pi yet").into_response(),
    }
}

fn router(w: Web) -> Router {
    let mut r = Router::new().route("/", get(ui)).route("/api/rpc", post(rpc).layer(axum::extract::DefaultBodyLimit::max(24 << 20))).route("/api/events", get(events))
        .route("/api/pair", post(pair)).route("/manifest.webmanifest", get(manifest)).route("/icon-192.png", get(|| async { png(ICON_192) }))
        .route("/sw.js", get(|| async { ([("content-type", "text/javascript; charset=utf-8"), ("cache-control", "no-cache")], SERVICE_WORKER) })).route("/icon-512.png", get(|| async { png(ICON_512) }))
        .route("/mascot/{name}", get(mascot)).route("/badge.png", get(|| async { png(BADGE) })).route("/.well-known/assetlinks.json", get(assetlinks)).route("/app.apk", get(apk))
        .route("/voice/sdk.js", get(voice_sdk)).route("/oauth/callback", get(oauth_callback)).route("/screen/ws", get(screen_ws)).route("/screen/{*path}", get(screen_file));
    // the coding engines' endpoints are for this device only, never the Tailscale (and Funnel) side
    if !w.trust_tailscale {
        r = r.route("/mcp", post(mcp)).route("/llm/status", get(llm_status)).route("/llm/{family}/{*path}", post(llm).layer(axum::extract::DefaultBodyLimit::max(32 << 20)));
    }
    r.with_state(w)
}

pub async fn serve(b: Arc<Broker>) -> anyhow::Result<()> {
    let bind = b.cfg.s("general.web_bind");
    let ts_enabled = b.cfg.get("general.tailscale_users").and_then(|v| v.as_array()).map(|a| !a.is_empty()).unwrap_or(false);
    if ts_enabled {
        let p = crate::config::run_dir().join("web-ts.sock");
        let _ = std::fs::remove_file(&p);
        let ul = tokio::net::UnixListener::bind(&p)?;
        crate::broker::set_perms(&p, 0o600, "");
        let app = router(Web { b: b.clone(), trust_tailscale: true });
        tokio::spawn(async move { let _ = axum::serve(ul, app).await; });
        eprintln!("agentd: tailscale endpoint at {} (run: tailscale serve --bg unix:{})", p.display(), p.display());
    }
    let l = tokio::net::TcpListener::bind(&bind).await?;
    eprintln!("agentd: web UI on http://{bind}/");
    axum::serve(l, router(Web { b, trust_tailscale: false }).into_make_service_with_connect_info::<std::net::SocketAddr>()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test] async fn the_engine_endpoints_know_who_is_calling() {
        // a real connection on this machine: /proc names our own user and process
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let client = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (_server, peer) = l.accept().unwrap();
        assert_eq!(peer, client.local_addr().unwrap());
        let owner = local_owner(peer, port);
        assert_eq!(owner, Some((unsafe { libc::geteuid() }, vec![std::process::id() as i32])), "found in /proc/net/tcp");
        // the same source port towards another place is a different connection
        assert!(local_owner(peer, port.wrapping_add(1)).is_none());
        // a connection from elsewhere is not ours to look up
        assert!(local_owner("203.0.113.9:4242".parse().unwrap(), port).is_none());
        // the human's program may use the shared token; the agent's user, or nobody we can find, may not
        assert!(shared_allowed(owner.clone(), u32::MAX));
        assert!(!shared_allowed(owner.clone(), owner.unwrap().0), "the agent's own user");
        assert!(!shared_allowed(Some((0, vec![])), u32::MAX), "a closed socket: no process holds it");
        assert!(!shared_allowed(None, u32::MAX));
        // a hung-up connection disappears or loses its owner, so it can never pass
        drop(client);
        assert!(!shared_allowed(local_owner(peer, port), u32::MAX));

        let b = crate::broker::test_broker();
        let with = |t: &str, host: &str| { let mut h = HeaderMap::new(); h.insert("authorization", format!("Bearer {t}").parse().unwrap()); h.insert("host", host.parse().unwrap()); h };
        assert!(engine_auth(&b, &with("wrong", "127.0.0.1:47800"), None).await.is_err());
        // a page that rebinds its own domain to this device names that domain
        assert!(engine_auth(&b, &with(&b.mcp_token, "evil.example:47800"), None).await.is_err());
        assert!(matches!(engine_auth(&b, &with(&b.mcp_token, "localhost:47800"), None).await, Ok(EngineAuth::Shared)));
        // an engine's token names its task
        let t = b.handle(&Caller::Human("pi".into()), "task.submit", json!({"prompt": "build"})).await.unwrap()["id"].as_str().unwrap().to_string();
        b.running.lock().unwrap().insert(t.clone());
        let tok = b.handle(&Caller::Brain, "engine.token", json!({"task_id": t})).await.unwrap()["token"].as_str().unwrap().to_string();
        assert!(matches!(engine_auth(&b, &with(&tok, "127.0.0.1:47800"), None).await, Ok(EngineAuth::Task(x)) if x == t));
        // a brain restart puts the task back in the queue: refused meanwhile, but not forgotten
        b.running.lock().unwrap().remove(&t);
        b.store.exec("UPDATE tasks SET status='queued' WHERE id=?", rusqlite::params![t]);
        assert!(b.engine_task(&tok).is_none());
        b.running.lock().unwrap().insert(t.clone());
        assert_eq!(b.engine_task(&tok).as_deref(), Some(t.as_str()));
    }

    #[tokio::test] async fn the_internet_side_needs_a_key() {
        let b = crate::broker::test_broker();
        b.cfg_test_tailscale_user("me@x.io");
        let w = Web { b: b.clone(), trust_tailscale: true };
        let h = |kv: &[(&'static str, &str)]| { let mut m = HeaderMap::new(); for (k, v) in kv { m.insert(*k, v.parse().unwrap()); } m };
        let me = [("host", "pi.tail1.ts.net"), ("x-forwarded-for", "100.64.0.9"), ("tailscale-user-login", "me@x.io")];
        assert!(human(&w, &h(&me), None).is_some(), "the human on the tailnet");
        let mut funnel = me.to_vec();
        funnel[1] = ("x-forwarded-for", "203.0.113.7");
        funnel.push(("tailscale-funnel-request", "?1"));
        assert!(human(&w, &h(&funnel), None).is_none(), "an identity header through Funnel counts for nothing");
        let start = b.handle(&Caller::Human("pi".into()), "device.pair_start", json!({})).await.unwrap();
        let key = b.pair_finish(start["code"].as_str().unwrap(), "Pixel").unwrap();
        let auth = format!("Bearer {key}");
        let phone = [("x-forwarded-for", "203.0.113.7"), ("tailscale-funnel-request", "?1"), ("authorization", auth.as_str())];
        assert_eq!(human(&w, &h(&phone), None), Some(Caller::Human("device:Pixel".into())));
        assert_eq!(human(&w, &h(&[("tailscale-funnel-request", "?1")]), Some(&key)), Some(Caller::Human("device:Pixel".into())), "the screen's websocket");
    }
    #[test] fn programs_on_this_device_are_not_the_human() {
        let h = |ip: &str| { let mut m = HeaderMap::new(); if !ip.is_empty() { m.insert("x-forwarded-for", ip.parse().unwrap()); } m };
        assert!(from_this_device(&h("127.0.0.1")) && from_this_device(&h("")) && from_this_device(&h("nonsense")));
        assert!(!from_this_device(&h("203.0.113.7")) && from_this_device(&h("203.0.113.7, 127.0.0.1")));
    }
    #[test] fn other_websites_cannot_use_the_tailscale_identity() {
        let h = |kv: &[(&'static str, &'static str)]| { let mut m = HeaderMap::new(); for (k, v) in kv { m.insert(*k, v.parse().unwrap()); } m };
        assert!(same_site(&h(&[("host", "pi.ts.net")])));
        assert!(same_site(&h(&[("host", "pi.ts.net"), ("origin", "https://pi.ts.net"), ("sec-fetch-site", "same-origin")])));
        assert!(same_site(&h(&[("host", "localhost"), ("x-forwarded-host", "pi.ts.net"), ("origin", "https://pi.ts.net")])));
        for bad in [&[("host", "pi.ts.net"), ("origin", "https://evil.example")][..], &[("host", "localhost"), ("x-forwarded-host", "pi.ts.net"), ("origin", "https://localhost")], &[("host", "pi.ts.net"), ("origin", "null")], &[("host", "pi.ts.net"), ("sec-fetch-site", "cross-site")],
                    &[("host", "pi.ts.net"), ("origin", "https://pi.ts.net.evil.example")]] { assert!(!same_site(&h(bad)), "{bad:?}"); }
    }

    #[test]
    fn novnc_paths_stay_inside_the_package() {
        assert_eq!(novnc_file("app/ui.js").unwrap(), (std::path::PathBuf::from("/usr/share/novnc/app/ui.js"), "text/javascript"));
        for bad in ["", "../../etc/passwd.js", "app/../../x.js", "/etc/x.js", "./x.js", "noext", "x.sh"] {
            assert!(novnc_file(bad).is_none(), "{bad} must be refused");
        }
    }

    #[test]
    fn token_is_read_from_the_query() {
        assert_eq!(query_token(Some("a=1&token=abc")), Some("abc"));
        assert_eq!(query_token(Some("xtoken=abc")), None);
        assert_eq!(query_token(None), None);
    }
}
