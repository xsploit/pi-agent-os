//! Model client, used only inside the broker (it holds the keys).
//! Internal message format = OpenAI chat format (what Vercel AI Gateway,
//! OpenAI and Ollama speak). Anthropic's native API is translated, and its
//! raw content blocks are kept on assistant messages (`_anthropic`) so thinking
//! blocks are replayed unchanged on the next turn.
use crate::config::Config;
use anyhow::{bail, Context};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

pub struct Target { pub provider: String, pub kind: String, pub base: String, pub key: String, pub model: String }

/// Resolve a team role to an endpoint; walks `fallback` when the provider has no key.
pub fn resolve(cfg: &Config, keys: &HashMap<String, String>, role: &str) -> anyhow::Result<Target> {
    let mut role = role.to_string();
    for _ in 0..4 {
        let r = cfg.get(&format!("roles.{role}")).with_context(|| format!("no role {role}"))?.clone();
        let provider = r["provider"].as_str().unwrap_or("vercel").to_string();
        let p = cfg.get(&format!("providers.{provider}")).with_context(|| format!("no provider {provider}"))?.clone();
        let key_env = p["key_env"].as_str().unwrap_or("");
        let key = if key_env.is_empty() { String::new() } else { keys.get(key_env).cloned().unwrap_or_default() };
        if !key_env.is_empty() && key.is_empty() {
            if let Some(f) = r["fallback"].as_str() { role = f.into(); continue; }
            bail!("role {role}: provider {provider} has no key ({key_env} missing in /etc/piagent/keys.env)");
        }
        return Ok(Target { provider, kind: p["kind"].as_str().unwrap_or("openai").into(),
            base: p["base_url"].as_str().unwrap_or("").trim_end_matches('/').into(), key,
            model: r["model"].as_str().unwrap_or("").into() });
    }
    bail!("fallback loop for role {role}")
}

pub async fn chat(http: &reqwest::Client, t: &Target, messages: &[Value], tools: &[Value], effort: Option<&str>) -> anyhow::Result<Value> {
    match t.kind.as_str() {
        "anthropic" => anthropic(http, t, messages, tools, effort).await,
        _ => openai(http, t, messages, tools, effort).await,
    }
}

async fn openai(http: &reqwest::Client, t: &Target, messages: &[Value], tools: &[Value], effort: Option<&str>) -> anyhow::Result<Value> {
    let msgs: Vec<Value> = messages.iter().map(|m| { let mut m = m.clone(); if let Some(o) = m.as_object_mut() { o.remove("_anthropic"); } m }).collect();
    let mut body = json!({"model": t.model, "messages": msgs});
    if !tools.is_empty() { body["tools"] = json!(tools); body["tool_choice"] = json!("auto"); }
    if let Some(e) = effort { if t.provider != "local" { body["reasoning_effort"] = json!(e); } }
    let mut rq = http.post(format!("{}/chat/completions", t.base)).json(&body).timeout(Duration::from_secs(600));
    if !t.key.is_empty() { rq = rq.bearer_auth(&t.key); }
    let r = rq.send().await.context("model request failed")?;
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(json!({}));
    if !status.is_success() { bail!("{} {}: {}", t.provider, status, v["error"].to_string().chars().take(600).collect::<String>()); }
    let mut msg = v["choices"][0]["message"].clone();
    if msg.is_null() { bail!("no message in response: {}", v.to_string().chars().take(400).collect::<String>()); }
    msg["role"] = json!("assistant");
    Ok(json!({"message": msg, "usage": v["usage"], "model": t.model}))
}

/// "anthropic/claude-opus-5.5" (gateway slug) -> "claude-opus-5-5" (direct API id).
pub fn anthropic_id(m: &str) -> String { m.trim_start_matches("anthropic/").replace('.', "-") }

fn to_anthropic(messages: &[Value]) -> (String, Vec<Value>) {
    let mut system = String::new();
    let mut out: Vec<Value> = vec![];
    let push = |out: &mut Vec<Value>, role: &str, blocks: Vec<Value>| {
        if let Some(last) = out.last_mut() {
            if last["role"] == role { last["content"].as_array_mut().unwrap().extend(blocks); return; }
        }
        out.push(json!({"role": role, "content": blocks}));
    };
    for m in messages {
        match m["role"].as_str().unwrap_or("") {
            "system" => { if !system.is_empty() { system.push_str("\n\n"); } system.push_str(m["content"].as_str().unwrap_or("")); }
            "assistant" => {
                if let Some(raw) = m.get("_anthropic") { push(&mut out, "assistant", raw.as_array().cloned().unwrap_or_default()); continue; }
                let mut b = vec![];
                if let Some(t) = m["content"].as_str() { if !t.is_empty() { b.push(json!({"type": "text", "text": t})); } }
                for tc in m["tool_calls"].as_array().cloned().unwrap_or_default() {
                    let input: Value = serde_json::from_str(tc["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
                    b.push(json!({"type": "tool_use", "id": tc["id"], "name": tc["function"]["name"], "input": input}));
                }
                push(&mut out, "assistant", b);
            }
            "tool" => push(&mut out, "user", vec![json!({"type": "tool_result", "tool_use_id": m["tool_call_id"], "content": m["content"]})]),
            _ => {
                let blocks = match &m["content"] {
                    Value::String(s) => vec![json!({"type": "text", "text": s})],
                    Value::Array(parts) => parts.iter().filter_map(|p| match p["type"].as_str() {
                        Some("text") => Some(json!({"type": "text", "text": p["text"]})),
                        Some("image_url") => {
                            let url = p["image_url"]["url"].as_str().unwrap_or("");
                            let (meta, data) = url.split_once(',')?;
                            let mime = meta.trim_start_matches("data:").trim_end_matches(";base64");
                            Some(json!({"type": "image", "source": {"type": "base64", "media_type": mime, "data": data}}))
                        }
                        _ => None }).collect(),
                    _ => vec![],
                };
                push(&mut out, "user", blocks);
            }
        }
    }
    (system, out)
}

async fn anthropic(http: &reqwest::Client, t: &Target, messages: &[Value], tools: &[Value], effort: Option<&str>) -> anyhow::Result<Value> {
    let (system, msgs) = to_anthropic(messages);
    let model = anthropic_id(&t.model);
    let atools: Vec<Value> = tools.iter().map(|x| json!({"name": x["function"]["name"], "description": x["function"]["description"],
        "input_schema": x["function"]["parameters"]})).collect();
    let mut body = json!({"model": model, "max_tokens": 16000, "messages": msgs, "thinking": {"type": "adaptive"}});
    if !system.is_empty() { body["system"] = json!(system); }
    if !atools.is_empty() { body["tools"] = json!(atools); }
    body["output_config"] = json!({"effort": effort.unwrap_or("high")});
    let mut rq = http.post(format!("{}/v1/messages", t.base)).json(&body).timeout(Duration::from_secs(900))
        .header("x-api-key", &t.key).header("anthropic-version", "2023-06-01");
    if model.contains("opus-5") || model.contains("fable-5") || model.contains("sonnet-5-5") {
        body["fallbacks"] = json!("default");
        rq = http.post(format!("{}/v1/messages", t.base)).json(&body).timeout(Duration::from_secs(900))
            .header("x-api-key", &t.key).header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", "server-side-fallback-2026-07-01");
    }
    let r = rq.send().await.context("anthropic request failed")?;
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(json!({}));
    if !status.is_success() { bail!("anthropic {status}: {}", v["error"].to_string().chars().take(600).collect::<String>()); }
    if v["stop_reason"] == "refusal" { bail!("model refused: {}", v["stop_details"]); }
    let content = v["content"].as_array().cloned().unwrap_or_default();
    let text: Vec<String> = content.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str().map(String::from)).collect();
    let calls: Vec<Value> = content.iter().filter(|b| b["type"] == "tool_use").map(|b| json!({"id": b["id"], "type": "function",
        "function": {"name": b["name"], "arguments": b["input"].to_string()}})).collect();
    let mut msg = json!({"role": "assistant", "content": text.join("\n"), "_anthropic": content});
    if !calls.is_empty() { msg["tool_calls"] = json!(calls); }
    Ok(json!({"message": msg, "usage": v["usage"], "model": model}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn ids() { assert_eq!(anthropic_id("anthropic/claude-opus-5.5"), "claude-opus-5-5"); assert_eq!(anthropic_id("anthropic/claude-fable-5.2"), "claude-fable-5-2"); }
    #[test] fn translate() {
        let m = vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "hi"}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "t1", "type": "function", "function": {"name": "ls", "arguments": "{\"p\":1}"}}]}),
            json!({"role": "tool", "tool_call_id": "t1", "content": "out"}),
            json!({"role": "user", "content": [{"type": "text", "text": "see"}, {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,QUJD"}}]})];
        let (s, a) = to_anthropic(&m);
        assert_eq!(s, "sys");
        assert_eq!(a.len(), 3);
        assert_eq!(a[1]["content"][0]["input"]["p"], 1);
        assert_eq!(a[2]["content"][0]["type"], "tool_result");
        assert_eq!(a[2]["content"][2]["source"]["media_type"], "image/jpeg");
    }
    #[test] fn role_fallback() {
        let cfg = Config::from_str("").unwrap();
        let mut keys = HashMap::new();
        keys.insert("AI_GATEWAY_API_KEY".to_string(), "k".to_string());
        let t = resolve(&cfg, &keys, "watcher").unwrap(); // local needs no key
        assert_eq!(t.provider, "local");
        let t = resolve(&cfg, &keys, "hardest").unwrap();
        assert_eq!(t.model, "anthropic/claude-fable-5.2");
        assert!(resolve(&cfg, &HashMap::new(), "operator").is_err());
    }
}
