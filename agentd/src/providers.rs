//! Model providers the human can configure in Settings: keys, own
//! OpenAI-compatible endpoints, and which model each role uses.
//! Keys go in, never out; only the broker uses them.
use crate::broker::Broker;
use crate::config;
use anyhow::{bail, Context};
use rusqlite::params;
use serde_json::{json, Map, Value};
use std::time::Duration;

fn s<'a>(p: &'a Value, k: &str) -> &'a str { p[k].as_str().unwrap_or("") }

/// https anywhere, plain http only on this device (local models).
fn base_url(u: &str) -> anyhow::Result<String> {
    let url = reqwest::Url::parse(u.trim()).context("not a web address")?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if !(url.scheme() == "https" || url.scheme() == "http" && local) || !url.username().is_empty() || url.query().is_some() {
        bail!("use an https:// address (http:// only for this device)");
    }
    Ok(url.as_str().trim_end_matches('/').into())
}

/// What a provider is, in words for the settings page.
fn provider_title(id: &str, v: &Value) -> String {
    match id {
        "vercel" => "Vercel AI Gateway (DeepSeek, Gemini and others; never GPT or Claude)".into(),
        "chatgpt" => "ChatGPT plan (GPT on your subscription)".into(),
        "anthropic" => "Anthropic (Claude, your own key)".into(),
        "openai" => "OpenAI API (your own key)".into(),
        "local" => "This Pi (local models)".into(),
        "meta" => "Meta".into(),
        _ => format!("{id} ({})", s(v, "base_url")),
    }
}

impl Broker {
    fn own_providers(&self) -> Map<String, Value> { serde_json::from_str(&self.setting("providers")).unwrap_or_default() }

    /// Providers from the config file plus the human's own.
    fn providers(&self) -> Map<String, Value> {
        let mut all = self.cfg.get("providers").and_then(|p| p.as_object()).cloned().unwrap_or_default();
        for (k, v) in self.own_providers() { all.entry(k).or_insert(v); }
        all
    }

    pub fn role_choice(&self, role: &str) -> Option<(String, String)> {
        let v: Value = serde_json::from_str(&self.setting(&format!("role:{role}"))).ok()?;
        Some((v["provider"].as_str()?.into(), v["model"].as_str()?.into()))
    }

    /// The endpoint, model and key a role uses right now.
    pub async fn target(&self, role: &str) -> anyhow::Result<crate::llm::Target> {
        let mut cfg = self.cfg.clone();
        cfg.v["providers"] = Value::Object(self.providers());
        let keys = self.keys.read().unwrap().clone();
        let mut t = crate::llm::resolve(&cfg, &keys, role, &|r| self.role_choice(r))?;
        if t.kind == "chatgpt" { self.plan_credentials(&mut t).await?; }
        Ok(t)
    }

    /// The ChatGPT plan with one given model (smart mode).
    pub async fn plan_target(&self, model: &str) -> anyhow::Result<crate::llm::Target> {
        let all = self.providers();
        let base = s(all.get("chatgpt").context("no chatgpt provider")?, "base_url").trim_end_matches('/').to_string();
        let mut t = crate::llm::Target { provider: "chatgpt".into(), kind: "chatgpt".into(), base, key: String::new(), model: model.into(), account: String::new() , speed: String::new() };
        self.plan_credentials(&mut t).await?;
        Ok(t)
    }

    /// The ChatGPT plan's token, and for a sign-in by code ChatGPT's Codex endpoint and account.
    async fn plan_credentials(&self, t: &mut crate::llm::Target) -> anyhow::Result<()> {
        t.key = self.accounts.chatgpt_token().await?;
        if let Some(account) = self.accounts.codex_backend() { t.kind = "codex".into(); t.base = crate::accounts::CODEX_BASE.into(); t.account = account; }
        Ok(())
    }

    /// The thinking level the human chose for a role ("" or none: the model's default).
    pub fn role_effort(&self, role: &str) -> Option<String> {
        let v: Value = serde_json::from_str(&self.setting(&format!("role:{role}"))).ok()?;
        v["effort"].as_str().filter(|e| crate::llm::EFFORTS.contains(e)).map(String::from)
    }
    /// The speed the human chose for a role ("" = the provider's default).
    pub fn role_speed(&self, role: &str) -> String {
        serde_json::from_str::<Value>(&self.setting(&format!("role:{role}"))).ok().and_then(|v| v["speed"].as_str().map(String::from)).unwrap_or_default()
    }
    pub fn provider_ready(&self, id: &str) -> bool { self.providers().get(id).map(|v| self.ready(v)).unwrap_or(false) }

    fn ready(&self, p: &Value) -> bool {
        if p["kind"] == "chatgpt" { return self.accounts.has_chatgpt(); }
        s(p, "key_env").is_empty() || self.keys.read().unwrap().get(s(p, "key_env")).map(|k| !k.is_empty()).unwrap_or(false)
    }

    /// Change one key in keys.env, leaving the other lines as they are.
    pub fn save_key(&self, name: &str, value: &str) -> anyhow::Result<()> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        if name.is_empty() { bail!("this provider needs no key"); }
        if value.len() > 4000 || value.chars().any(|c| c.is_control() || c.is_whitespace() || "\"'#".contains(c)) { bail!("that does not look like a key"); }
        let mut keys = self.keys.write().unwrap();
        let path = config::etc().join("keys.env");
        let old = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let mut lines: Vec<String> = old.lines().filter(|l| l.split('=').next().map(str::trim) != Some(name)).map(String::from).collect();
        if !value.is_empty() { lines.push(format!("{name}={value}")); }
        std::fs::create_dir_all(config::etc())?;
        let tmp = path.with_extension("new");
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(format!("{}\n", lines.join("\n")).as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        if value.is_empty() { keys.remove(name); } else { keys.insert(name.into(), value.into()); }
        Ok(())
    }

    async fn models(&self, id: &str, v: &Value) -> anyhow::Result<Value> {
        let base = s(v, "base_url").to_string();
        // the Codex endpoint lists no models; these are the plan's (Codex's own list)
        if v["kind"] == "chatgpt" && self.accounts.codex_backend().is_some() {
            return Ok(json!(["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra", "gpt-6.1-sol", "gpt-6-astra", "gpt-6-sol", "gpt-6-luna", "gpt-5.6-luna"]
                .iter().map(|m| json!({"id": m, "name": m.replace("gpt-", "GPT-"), "plan": true, "efforts": ["low", "medium", "high", "xhigh"]})).collect::<Vec<_>>()));
        }
        let key = if v["kind"] == "chatgpt" { self.accounts.chatgpt_token().await? } else { self.keys.read().unwrap().get(s(v, "key_env")).cloned().unwrap_or_default() };
        let mut rq = if v["kind"] == "anthropic" {
            self.ctx.http_no_redirect.get(format!("{}/v1/models", s(v, "base_url"))).header("x-api-key", &key).header("anthropic-version", "2023-06-01")
        } else {
            self.ctx.http_no_redirect.get(format!("{}/models", s(v, "base_url")))
        };
        if v["kind"] != "anthropic" && !key.is_empty() { rq = rq.bearer_auth(&key); }
        let r = rq.timeout(Duration::from_secs(20)).send().await.map_err(|e| e.without_url())?;
        if !r.status().is_success() { bail!("{id} answered {}", r.status().as_u16()); }
        let v: Value = r.json().await?;
        let rows = v["data"].as_array().or(v["models"].as_array()).cloned().unwrap_or_default();
        // per million tokens; the gateway gives dollars per token
        let price = |x: &Value| x.as_str().and_then(|t| t.parse::<f64>().ok()).or(x.as_f64()).map(|p| (p * 1e6 * 1000.0).round() / 1000.0);
        Ok(json!(rows.iter().filter(|m| m["visibility"].is_null() || m["visibility"] == "list")
            .filter(|m| m["type"].is_null() || m["type"] == "language")
            .filter_map(|m| {
                let id = m["id"].as_str().or(m["slug"].as_str())?;
                // GPT and Claude never through the gateway: not even offered
                if crate::llm::gateway_forbidden(&base, id) { return None; }
                // the thinking levels the catalog lists for this model; none listed: only its default
                let efforts: Option<Vec<&str>> = m["reasoning_options"].as_array().map(|o| o.iter().filter(|x| x["type"] == "effort")
                    .filter_map(|x| x["values"].as_array()).flatten().filter_map(|v| v.as_str()).filter(|v| crate::llm::EFFORTS.contains(v)).collect());
                Some(json!({"id": id, "name": m["name"].as_str().or(m["display_name"].as_str()).unwrap_or(id), "context": m["context_window"],
                    "input": price(&m["pricing"]["input"]), "output": price(&m["pricing"]["output"]), "efforts": efforts}))
            }).take(1000).collect::<Vec<_>>()))
    }

    /// Human-only RPC (checked by the caller).
    pub async fn handle_providers(&self, method: &str, p: &Value) -> anyhow::Result<Value> {
        let id = s(p, "id");
        let all = self.providers();
        let find = || all.get(id).with_context(|| format!("no provider '{id}'"));
        Ok(match method {
            "provider.list" => json!(all.iter().map(|(k, v)| json!({"id": k, "kind": v["kind"], "base_url": v["base_url"], "title": provider_title(k, v),
                "needs_key": !s(v, "key_env").is_empty(), "ready": self.ready(v), "own": v["own"] == true,
                "speeds": crate::llm::speeds(s(v, "kind"), s(v, "base_url").contains("ai-gateway.vercel.sh")).iter().map(|(v, l)| json!({"value": v, "label": l})).collect::<Vec<_>>()})).collect::<Vec<_>>()),
            "provider.key" => { self.save_key(s(find()?, "key_env"), s(p, "key").trim())?; json!({"ok": true}) }
            "provider.models" => self.models(id, find()?).await?,
            "provider.add" => {
                let name: String = s(p, "name").to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).take(24).collect();
                if name.is_empty() || all.contains_key(&name) { bail!("choose another name"); }
                if !["openai", "anthropic"].contains(&s(p, "kind")) { bail!("kind must be openai or anthropic"); }
                let base = base_url(s(p, "base_url"))?;
                let key = s(p, "key").trim();
                let key_env = if key.is_empty() { String::new() } else { format!("CUSTOM_{}_KEY", name.to_uppercase()) };
                if !key.is_empty() { self.save_key(&key_env, key)?; }
                let mut own = self.own_providers();
                own.insert(name.clone(), json!({"kind": p["kind"], "base_url": base, "key_env": key_env, "own": true}));
                self.set_setting("providers", &Value::Object(own).to_string());
                json!({"id": name})
            }
            "provider.remove" => {
                let v = find()?;
                if v["own"] != true { bail!("built-in providers cannot be removed"); }
                if !s(v, "key_env").is_empty() { self.save_key(s(v, "key_env"), "")?; }
                let mut own = self.own_providers();
                own.remove(id);
                self.set_setting("providers", &Value::Object(own).to_string());
                json!({"ok": true})
            }
            "role.list" => json!(self.cfg.get("roles").and_then(|r| r.as_object()).into_iter().flatten().map(|(k, v)| {
                let choice = self.role_choice(k);
                let custom = choice.is_some();
                let (provider, model) = choice.unwrap_or((s(v, "provider").into(), s(v, "model").into()));
                json!({"id": k, "about": v["about"], "provider": provider, "model": model, "custom": custom, "fallback": v["fallback"], "effort": self.role_effort(k).unwrap_or_default(), "speed": self.role_speed(k)})
            }).collect::<Vec<_>>()),
            "role.set" => {
                if id.contains('.') || self.cfg.get(&format!("roles.{id}")).is_none() { bail!("no such role"); }
                // an empty provider goes back to the default
                if s(p, "provider").is_empty() {
                    self.store.exec("DELETE FROM settings WHERE key=?", params![format!("role:{id}")]);
                    return Ok(json!({"ok": true}));
                }
                if !all.contains_key(s(p, "provider")) { bail!("no such provider"); }
                let model = s(p, "model").trim();
                if model.is_empty() || model.len() > 200 { bail!("choose a model"); }
                if crate::llm::gateway_forbidden(s(&all[s(p, "provider")], "base_url"), model) { bail!("GPT and Claude models never go through Vercel: pick ChatGPT plan for GPT, or Anthropic for Claude"); }
                let effort = s(p, "effort");
                if !effort.is_empty() && !crate::llm::EFFORTS.contains(&effort) { bail!("thinking is one of {} (or empty for the model's default)", crate::llm::EFFORTS.join(", ")); }
                let pv = &all[s(p, "provider")];
                let speed = s(p, "speed");
                if !crate::llm::speeds(s(pv, "kind"), s(pv, "base_url").contains("ai-gateway.vercel.sh")).iter().any(|(v, _)| *v == speed) { bail!("that speed is not offered for this provider"); }
                self.set_setting(&format!("role:{id}"), &json!({"provider": p["provider"], "model": model, "effort": effort, "speed": speed}).to_string());
                json!({"ok": true})
            }
            _ => bail!("unknown method {method}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{test_broker, Caller};
    fn pi() -> Caller { Caller::Human("pi".into()) }

    #[tokio::test] async fn the_human_picks_providers_and_models() {
        let b = test_broker();
        assert!(b.target("operator").await.is_err()); // no key yet
        b.handle(&pi(), "role.set", json!({"id": "operator", "provider": "local", "model": "qwen3:4b"})).await.unwrap();
        assert_eq!(b.target("operator").await.unwrap().model, "qwen3:4b");
        b.handle(&pi(), "role.set", json!({"id": "operator", "provider": "chatgpt", "model": "gpt-6.2-sol"})).await.unwrap();
        assert!(b.target("operator").await.err().unwrap().to_string().contains("ChatGPT"));
        b.handle(&pi(), "role.set", json!({"id": "operator", "provider": ""})).await.unwrap();
        assert!(b.handle(&pi(), "role.set", json!({"id": "nope", "provider": "local", "model": "x"})).await.is_err());
        assert!(b.handle(&Caller::Brain, "role.set", json!({"id": "operator", "provider": "local", "model": "x"})).await.is_err());
    }

    #[tokio::test] async fn own_endpoints_keep_their_keys_private() {
        let b = test_broker();
        for bad in ["http://example.com/v1", "ftp://x", "https://u:p@x.io", "https://x.io/?a=1"] { assert!(base_url(bad).is_err(), "{bad}"); }
        // removing the only key must not touch anyone else's, so keep this test's keys.env in memory terms only
        let add = json!({"name": "My Box", "kind": "openai", "base_url": "https://llm.example/v1/", "key": "topsecretkey"});
        assert_eq!(b.handle(&pi(), "provider.add", add).await.unwrap()["id"], "mybox");
        assert!(!b.handle(&pi(), "provider.list", json!({})).await.unwrap().to_string().contains("topsecret"));
        b.handle(&pi(), "role.set", json!({"id": "coder", "provider": "mybox", "model": "m"})).await.unwrap();
        let t = b.target("coder").await.unwrap();
        assert_eq!((t.base.as_str(), t.key.as_str()), ("https://llm.example/v1", "topsecretkey"));
        assert!(b.handle(&pi(), "provider.key", json!({"id": "meta", "key": "a\nOTHER=b"})).await.is_err());
        assert!(b.handle(&pi(), "provider.remove", json!({"id": "vercel"})).await.is_err());
        b.handle(&pi(), "provider.remove", json!({"id": "mybox"})).await.unwrap();
        assert!(b.target("coder").await.is_err());
        assert!(b.handle(&Caller::Brain, "provider.key", json!({"id": "meta", "key": "x"})).await.is_err());
        // a thinking level per role, checked
        b.handle(&pi(), "role.set", json!({"id": "operator", "provider": "vercel", "model": "deepseek/flash", "effort": "medium"})).await.unwrap();
        assert_eq!(b.role_effort("operator").as_deref(), Some("medium"));
        assert!(b.handle(&pi(), "role.set", json!({"id": "operator", "provider": "vercel", "model": "deepseek/flash", "effort": "max!"})).await.is_err());
        assert_eq!(b.handle(&pi(), "role.list", json!({})).await.unwrap().as_array().unwrap().iter().find(|r| r["id"] == "operator").unwrap()["effort"], "medium");
    }
}
