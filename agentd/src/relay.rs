//! Model relay for coding engines (Claude Agent SDK, Codex SDK). They run as the
//! unprivileged agent user and hold no keys: they call these few endpoints with
//! the local MCP token, and the broker adds the human's key or ChatGPT sign-in.
use crate::broker::Broker;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::time::Duration;

/// Where a call goes and with which credential.
struct Up { url: String, key: String, api_key_header: bool, gateway: bool }

async fn upstream(b: &Broker, family: &str, path: &str) -> Option<Up> {
    let key = |n: &str| b.keys.read().unwrap().get(n).filter(|k| !k.is_empty()).cloned();
    let gateway = || key("AI_GATEWAY_API_KEY").map(|key| Up { url: format!("https://ai-gateway.vercel.sh/v1/{path}"), key, api_key_header: false, gateway: true });
    match (family, path) {
        ("anthropic", "messages" | "messages/count_tokens") =>
            key("ANTHROPIC_API_KEY").map(|key| Up { url: format!("https://api.anthropic.com/v1/{path}"), key, api_key_header: true, gateway: false }).or_else(gateway),
        ("openai", "responses") => {
            let openai = |key| Up { url: "https://api.openai.com/v1/responses".into(), key, api_key_header: false, gateway: false };
            if b.accounts.has_chatgpt() { return b.accounts.chatgpt_token().await.ok().map(openai); }
            key("OPENAI_API_KEY").map(openai).or_else(gateway)
        }
        _ => None,
    }
}

/// Which engines can use the relay; the others need their own sign-in.
pub async fn status(b: &Broker) -> Response {
    Json(json!({"anthropic": upstream(b, "anthropic", "messages").await.is_some(), "openai": upstream(b, "openai", "responses").await.is_some()})).into_response()
}

/// The gateway names models "vendor/model".
fn gateway_body(body: &[u8], family: &str) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let m = v["model"].as_str()?.to_string();
    if !m.contains('/') { v["model"] = json!(format!("{family}/{m}")); }
    Some(v.to_string().into_bytes())
}

pub async fn forward(b: &Broker, family: &str, path: &str, h: &HeaderMap, body: Bytes) -> Response {
    let Some(up) = upstream(b, family, path).await else { return (StatusCode::NOT_FOUND, "no such relay, or no key or sign-in for it").into_response() };
    let body = if up.gateway { match gateway_body(&body, family) { Some(x) => x, None => return (StatusCode::BAD_REQUEST, "model is missing").into_response() } } else { body.to_vec() };
    let mut rq = b.ctx.http_no_redirect.post(&up.url).timeout(Duration::from_secs(1800)).header("content-type", "application/json").body(body);
    // only protocol headers pass through: never the local token, cookies or anything else
    for n in ["accept", "anthropic-version", "anthropic-beta", "openai-beta"] { if let Some(v) = h.get(n) { rq = rq.header(n, v.as_bytes()); } }
    rq = if up.api_key_header { rq.header("x-api-key", &up.key) } else { rq.bearer_auth(&up.key) };
    let r = match rq.send().await { Ok(r) => r, Err(e) => return (StatusCode::BAD_GATEWAY, format!("model service: {}", e.without_url())).into_response() };
    let mut out = Response::builder().status(r.status().as_u16());
    for n in ["content-type", "retry-after", "request-id", "x-request-id"] { if let Some(v) = r.headers().get(n) { out = out.header(n, v.as_bytes()); } }
    let stream = futures_util::stream::unfold(r, |mut r| async move {
        match r.chunk().await { Ok(Some(c)) => Some((Ok(c), r)), Ok(None) => None, Err(e) => Some((Err(std::io::Error::other(e.without_url())), r)) }
    });
    out.body(Body::from_stream(stream)).unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::test_broker;

    #[tokio::test] async fn only_known_paths_and_only_with_a_credential() {
        let b = test_broker();
        assert!(upstream(&b, "anthropic", "messages").await.is_none());
        b.keys.write().unwrap().insert("AI_GATEWAY_API_KEY".into(), "gw".into());
        assert!(upstream(&b, "anthropic", "messages").await.unwrap().gateway);
        b.keys.write().unwrap().insert("ANTHROPIC_API_KEY".into(), "ak".into());
        let u = upstream(&b, "anthropic", "messages").await.unwrap();
        assert!(u.url.starts_with("https://api.anthropic.com/") && u.api_key_header && u.key == "ak");
        for bad in ["../files", "files", "messages/../files", "organizations/api_keys"] { assert!(upstream(&b, "anthropic", bad).await.is_none(), "{bad}"); }
        assert!(upstream(&b, "openai", "files").await.is_none());
    }

    #[test] fn gateway_model_names() {
        let m = |x: &str| serde_json::from_slice::<Value>(&gateway_body(json!({"model": x}).to_string().as_bytes(), "openai").unwrap()).unwrap()["model"].clone();
        assert_eq!(m("gpt-6.2-sol"), "openai/gpt-6.2-sol");
        assert_eq!(m("openai/gpt-6.2-sol"), "openai/gpt-6.2-sol");
        assert!(gateway_body(b"{}", "openai").is_none());
    }
}
