//! Local web front end (chat UI, live events, approvals) + MCP adapter.
//! Binds to 127.0.0.1. Auth: the web token (readable by group agentctl), or a
//! Tailscale identity header when `tailscale serve` proxies an allowed login.
use crate::broker::{Broker, Caller};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_stream::wrappers::BroadcastStream;

const UI: &str = include_str!("../web/index.html");

fn bearer(h: &HeaderMap) -> String {
    h.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("").to_string()
}

#[derive(Clone)]
pub struct Web { b: Arc<Broker>, trust_tailscale: bool }

/// Constant-time token comparison.
fn token_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn human(w: &Web, h: &HeaderMap, query_token: Option<&str>) -> Option<Caller> {
    let b = &w.b;
    let t = bearer(h);
    if (!t.is_empty() && token_eq(&t, &b.web_token)) || query_token.map(|q| token_eq(q, &b.web_token)).unwrap_or(false) { return Some(Caller::Human("web".into())); }
    // tailscale serve adds these headers; trusted only on the root-only unix
    // socket that tailscaled proxies to (a local process could forge them on TCP)
    if !w.trust_tailscale { return None; }
    if let Some(login) = h.get("tailscale-user-login").and_then(|v| v.to_str().ok()) {
        let allowed = b.cfg.get("general.tailscale_users").and_then(|v| v.as_array()).map(|a| a.iter().any(|x| x.as_str() == Some(login))).unwrap_or(false);
        if allowed { return Some(Caller::Human(format!("tailscale:{login}"))); }
    }
    None
}

async fn ui() -> Html<&'static str> { Html(UI) }

async fn rpc(State(w): State<Web>, h: HeaderMap, Json(req): Json<Value>) -> Response {
    let b = w.b.clone();
    let Some(caller) = human(&w, &h, None) else { return (StatusCode::UNAUTHORIZED, "token required").into_response() };
    match b.handle(&caller, req["method"].as_str().unwrap_or(""), req["params"].clone()).await {
        Ok(v) => Json(json!({"result": v})).into_response(),
        Err(e) => Json(json!({"error": format!("{e:#}")})).into_response(),
    }
}

async fn events(State(w): State<Web>, h: HeaderMap, req: Request) -> Response {
    let b = w.b.clone();
    let q = req.uri().query().unwrap_or("").to_string();
    let tok = q.split('&').find_map(|kv| kv.strip_prefix("token=")).map(String::from);
    if human(&w, &h, tok.as_deref()).is_none() { return (StatusCode::UNAUTHORIZED, "token required").into_response(); }
    let stream = BroadcastStream::new(b.events.subscribe()).filter_map(|e| async move {
        e.ok().map(|v| Ok::<_, std::convert::Infallible>(format!("data: {v}\n\n")))
    });
    let mut r = axum::body::Body::from_stream(stream).into_response();
    r.headers_mut().insert("content-type", "text/event-stream".parse().unwrap());
    r.headers_mut().insert("cache-control", "no-cache".parse().unwrap());
    r
}

/// Minimal MCP (streamable HTTP, JSON responses) so external agents such as
/// Claude Code or Codex can use the OS tools - still under the same policy.
async fn mcp(State(w): State<Web>, h: HeaderMap, Json(req): Json<Value>) -> Response {
    let b = w.b.clone();
    if !token_eq(&bearer(&h), &b.mcp_token) { return (StatusCode::UNAUTHORIZED, "token required").into_response(); }
    let id = req["id"].clone();
    let method = req["method"].as_str().unwrap_or("");
    if id.is_null() { return StatusCode::ACCEPTED.into_response(); } // notification
    let client = h.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("client").split('/').next().unwrap_or("client").to_string();
    let caller = Caller::Mcp(client);
    let result = match method {
        "initialize" => Ok(json!({"protocolVersion": req["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}}, "serverInfo": {"name": "piagent", "version": crate::VERSION},
            "instructions": "Tools of the Pi Agent OS. Every call is checked by the OS policy; BLOCKED/DENIED results must not be retried."})),
        "ping" => Ok(json!({})),
        "tools/list" => b.handle(&caller, "tools.list", json!({})).await.map(|v| json!({"tools": v.as_array().cloned().unwrap_or_default().iter()
            .map(|t| json!({"name": t["name"], "description": t["description"], "inputSchema": t["parameters"]})).collect::<Vec<_>>()})),
        "tools/call" => b.handle(&caller, "tool.call", json!({"name": req["params"]["name"], "args": req["params"]["arguments"]})).await.map(|v| {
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

fn router(w: Web) -> Router {
    Router::new().route("/", get(ui)).route("/api/rpc", post(rpc)).route("/api/events", get(events))
        .route("/mcp", post(mcp)).with_state(w)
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
    axum::serve(l, router(Web { b, trust_tailscale: false })).await?;
    Ok(())
}
