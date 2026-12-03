//! Model combos (one tap sets every role), what is left on each account, and smart mode:
//! use the ChatGPT plan while it has quota, the chosen combo otherwise.
use crate::broker::Broker;
use crate::store::now;
use anyhow::{bail, Context};
use rusqlite::params;
use serde_json::{json, Map, Value};
use std::time::Duration;

fn s<'a>(p: &'a Value, k: &str) -> &'a str { p[k].as_str().unwrap_or("") }

const FLASH: &str = "deepseek/deepseek-v4.1-flash-1017";
/// How long smart mode stays off the plan after it refused a call.
const REST_S: f64 = 1800.0;

/// Built-in combos: (id, title, about). Their roles come from `builtin`.
const BUILTIN: &[(&str, &str, &str)] = &[
    ("deepseek", "DeepSeek only", "Cheapest. DeepSeek Flash does every job."),
    ("mixed", "DeepSeek + ChatGPT plan for hard jobs", "DeepSeek does the work; GPT on your ChatGPT plan steps in when a job is clearly hard."),
    ("plan", "ChatGPT plan", "GPT on your own ChatGPT plan for every job; background triage stays on DeepSeek."),
];
/// The plan's models (Codex's list for this plan).
const PLAN_BIG: &str = "gpt-6.2-sol";
const PLAN_SMALL: &str = "gpt-6.2-astra";

fn builtin(id: &str, role: &str, _default: &Value) -> Value {
    let flash = json!({"provider": "vercel", "model": FLASH});
    let plan = |m: &str| json!({"provider": "chatgpt", "model": m});
    match (id, role) {
        (_, "watcher") | ("deepseek", _) => flash,
        ("mixed", "hard" | "hardest") => plan(PLAN_BIG),
        ("mixed", _) => flash,
        (_, "operator" | "hard" | "hardest") => plan(PLAN_BIG),
        _ => plan(PLAN_SMALL),
    }
}

/// Percent left in the tightest window of Codex's rate-limit answer.
fn plan_left(limits: &Value) -> Option<i64> {
    ["primary", "secondary"].iter().filter_map(|w| limits[*w]["usedPercent"].as_i64()).map(|u| (100 - u).clamp(0, 100)).min()
}

impl Broker {
    fn default_roles(&self) -> Map<String, Value> { self.cfg.get("roles").and_then(|r| r.as_object()).cloned().unwrap_or_default() }
    fn own_combos(&self) -> Map<String, Value> { serde_json::from_str(&self.setting("combos")).unwrap_or_default() }
    fn roles_now(&self) -> Map<String, Value> {
        self.default_roles().into_iter().map(|(k, v)| {
            let (p, m) = self.role_choice(&k).unwrap_or((s(&v, "provider").into(), s(&v, "model").into()));
            (k, json!({"provider": p, "model": m}))
        }).collect()
    }
    fn combo_roles(&self, id: &str) -> Option<Map<String, Value>> {
        if BUILTIN.iter().any(|b| b.0 == id) { return Some(self.default_roles().into_iter().map(|(k, v)| { let r = builtin(id, &k, &v); (k, r) }).collect()); }
        self.own_combos().get(id)?["roles"].as_object().cloned()
    }

    fn smart(&self) -> Value { serde_json::from_str(&self.setting("smart")).unwrap_or(json!({"on": false, "model": "", "keep": 20})) }

    /// The plan model smart mode wants for this role right now.
    /// Background triage never uses the plan. Unknown quota counts as available: a refusal then rests it.
    pub fn smart_model(&self, role: &str) -> Option<String> {
        let v = self.smart();
        if v["on"] != true || role == "watcher" || s(&v, "model").is_empty() || !self.accounts.has_chatgpt() { return None; }
        if self.setting("smart_rest").parse::<f64>().unwrap_or(0.0) > now() { return None; }
        let plan: Value = serde_json::from_str(&self.setting("plan_usage")).unwrap_or_default();
        let fresh = plan["at"].as_f64().unwrap_or(0.0) > now() - 7200.0;
        if fresh && plan_left(&plan["limits"]).map(|l| l < v["keep"].as_i64().unwrap_or(20)).unwrap_or(false) { return None; }
        Some(s(&v, "model").into())
    }
    pub fn smart_refused(&self, why: &str) {
        eprintln!("agentd: smart mode leaves the ChatGPT plan alone for a while: {why}");
        self.set_setting("smart_rest", &(now() + REST_S).to_string());
    }

    async fn money(&self, url: &str, key_env: &str, field: &str) -> Value {
        let Some(key) = self.keys.read().unwrap().get(key_env).cloned().filter(|k| !k.is_empty()) else { return Value::Null };
        let Ok(r) = self.ctx.http_no_redirect.get(url).bearer_auth(key).timeout(Duration::from_secs(10)).send().await else { return json!({"error": "could not be reached"}) };
        if !r.status().is_success() { return json!({"error": format!("answered {}", r.status().as_u16())}); }
        let v: Value = r.json().await.unwrap_or_default();
        match v[field].as_f64().or_else(|| s(&v, field).parse().ok()) { Some(n) => json!({"left": n}), None => json!({"error": "gave no balance"}) }
    }

    /// What the models cost in tasks since `t`, by model (as reported by the gateway).
    fn spent(&self, t: f64) -> Value {
        json!(self.store.q("SELECT json_extract(data,'$.model') model, count(*) calls, sum(coalesce(json_extract(data,'$.usage.cost'),0.0)) cost
            FROM task_log WHERE kind='llm' AND ts>? GROUP BY 1 ORDER BY cost DESC, calls DESC LIMIT 8", params![t]))
    }

    pub async fn refresh_plan_usage(&self) -> anyhow::Result<()> {
        let limits = self.codex_limits().await?;
        self.set_setting("plan_usage", &json!({"at": now(), "limits": limits}).to_string());
        Ok(())
    }

    /// Human-only RPC (checked by the caller).
    pub async fn handle_combos(&self, method: &str, p: &Value) -> anyhow::Result<Value> {
        let id = s(p, "id");
        Ok(match method {
            "combo.list" => {
                let current = self.roles_now();
                let mut rows: Vec<Value> = BUILTIN.iter().map(|(id, title, about)| json!({"id": id, "title": title, "about": about, "own": false, "active": self.combo_roles(id).as_ref() == Some(&current)})).collect();
                rows.extend(self.own_combos().iter().map(|(id, c)| json!({"id": id, "title": c["title"], "about": "Your own", "own": true, "active": c["roles"].as_object() == Some(&current)})));
                json!(rows)
            }
            "combo.use" => {
                let roles = self.combo_roles(id).context("no such combo")?;
                // check everything first: a half-applied combo would be worse than an error
                for (role, r) in &roles {
                    if role != "watcher" && !self.provider_ready(s(r, "provider")) { bail!("set up {} first (Providers, or Accounts for chatgpt)", s(r, "provider")); }
                    if crate::llm::gateway_forbidden(if s(r, "provider") == "vercel" { "https://ai-gateway.vercel.sh/v1" } else { "" }, s(r, "model")) { bail!("this combo sends GPT or Claude through Vercel; that is never allowed"); }
                }
                let known = self.default_roles();
                for (role, r) in roles.iter().filter(|(k, _)| known.contains_key(*k)) { self.set_setting(&format!("role:{role}"), &r.to_string()); }
                json!({"ok": true})
            }
            "combo.save" => {
                let title = s(p, "title").trim();
                if title.is_empty() || title.chars().count() > 60 { bail!("give it a name of up to 60 characters"); }
                let mut own = self.own_combos();
                if own.len() >= 30 { bail!("30 combos at most; delete one first"); }
                let id = crate::store::new_id("combo");
                own.insert(id.clone(), json!({"title": title, "roles": self.roles_now()}));
                self.set_setting("combos", &Value::Object(own).to_string());
                json!({"id": id})
            }
            "combo.remove" => {
                let mut own = self.own_combos();
                own.remove(id).context("only your own combos can be deleted")?;
                self.set_setting("combos", &Value::Object(own).to_string());
                json!({"ok": true})
            }
            "smart.get" => {
                let mut v = self.smart();
                v["signed_in"] = json!(self.accounts.has_chatgpt());
                v["using"] = json!(self.smart_model("operator").is_some());
                v
            }
            "smart.set" => {
                let (on, model, keep) = (p["on"] == true, s(p, "model").trim(), p["keep"].as_i64().unwrap_or(20));
                if on && !self.accounts.has_chatgpt() { bail!("sign in with ChatGPT plan under Accounts first"); }
                if on && model.is_empty() || model.len() > 200 { bail!("choose a model for the plan"); }
                if !(0..=95).contains(&keep) { bail!("keep must be 0 to 95 percent"); }
                self.set_setting("smart", &json!({"on": on, "model": model, "keep": keep}).to_string());
                self.set_setting("smart_rest", "");
                json!({"ok": true})
            }
            "usage.get" => {
                let (gateway, fish, plan) = tokio::join!(
                    self.money("https://ai-gateway.vercel.sh/v1/credits", "AI_GATEWAY_API_KEY", "balance"),
                    self.money("https://api.fish.audio/wallet/self/api-credit", crate::voice::KEY, "credit"),
                    async { if self.codex_signed_in() { self.refresh_plan_usage().await.map_err(|e| format!("{e:#}")) } else { Ok(()) } });
                let saved: Value = serde_json::from_str(&self.setting("plan_usage")).unwrap_or_default();
                let plan = if !self.codex_signed_in() { Value::Null } else if let Err(e) = plan { json!({"error": e}) } else { json!({"left": plan_left(&saved["limits"]), "limits": saved["limits"]}) };
                json!({"gateway": gateway, "fish": fish, "plan": plan, "day": self.spent(now() - 86_400.0), "month": self.spent(now() - 30.0 * 86_400.0)})
            }
            _ => bail!("unknown method {method}"),
        })
    }
}

/// Keeps the plan percentage current while smart mode is on.
pub async fn watch_plan(b: std::sync::Arc<Broker>) {
    loop {
        tokio::time::sleep(Duration::from_secs(900)).await;
        if b.smart()["on"] == true && b.codex_signed_in() {
            if let Err(e) = b.refresh_plan_usage().await { eprintln!("agentd: plan usage unknown: {e:#}"); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{test_broker, Caller};
    fn pi() -> Caller { Caller::Human("pi".into()) }

    #[tokio::test] async fn one_tap_sets_every_role() {
        let b = test_broker();
        let e = b.handle(&pi(), "combo.use", json!({"id": "deepseek"})).await.unwrap_err().to_string();
        assert!(e.contains("vercel"), "{e}");
        assert!(b.role_choice("operator").is_none(), "nothing is half applied");
        b.keys.write().unwrap().insert("AI_GATEWAY_API_KEY".into(), "k".into());
        b.handle(&pi(), "combo.use", json!({"id": "deepseek"})).await.unwrap();
        assert!(b.roles_now().values().all(|r| r["model"] == FLASH));
        let active = |l: Value| l.as_array().unwrap().iter().filter(|c| c["active"] == true).map(|c| c["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(active(b.handle(&pi(), "combo.list", json!({})).await.unwrap()), ["DeepSeek only"]);
        // the plan combos need the ChatGPT plan sign-in, and put GPT there, never on the gateway
        assert!(b.handle(&pi(), "combo.use", json!({"id": "mixed"})).await.unwrap_err().to_string().contains("chatgpt"));
        let r = b.combo_roles("plan").unwrap();
        assert!(r.iter().all(|(k, v)| if k == "watcher" { v["provider"] == "vercel" } else { v["provider"] == "chatgpt" && v["model"].as_str().unwrap().starts_with("gpt-") }));
        assert_eq!(b.combo_roles("mixed").unwrap()["hard"]["provider"], "chatgpt");
        assert_eq!(b.combo_roles("mixed").unwrap()["coder"]["model"], FLASH);
        // an own combo saved before this rule cannot bring GPT back onto the gateway
        b.set_setting("combos", &json!({"old": {"title": "Old", "roles": {"operator": {"provider": "vercel", "model": "openai/gpt-6.2-sol"}}}}).to_string());
        assert!(b.handle(&pi(), "combo.use", json!({"id": "old"})).await.is_err());
        assert!(b.handle(&pi(), "role.set", json!({"id": "coder", "provider": "vercel", "model": "anthropic/claude-opus-5.5"})).await.is_err());
        // own combos
        b.handle(&pi(), "role.set", json!({"id": "coder", "provider": "vercel", "model": "x/y"})).await.unwrap();
        let mine = b.handle(&pi(), "combo.save", json!({"title": "Mine"})).await.unwrap();
        b.handle(&pi(), "combo.use", json!({"id": "deepseek"})).await.unwrap();
        b.handle(&pi(), "combo.use", mine.clone()).await.unwrap();
        assert_eq!(b.target("coder").await.unwrap().model, "x/y");
        b.handle(&pi(), "combo.remove", mine).await.unwrap();
        assert!(b.handle(&pi(), "combo.remove", json!({"id": "plan"})).await.is_err());
        for m in ["combo.use", "combo.save", "smart.set", "usage.get"] { assert!(b.handle(&Caller::Brain, m, json!({"id": "plan", "title": "t"})).await.is_err(), "{m}"); }
    }

    #[tokio::test] async fn smart_mode_follows_the_quota() {
        let b = test_broker();
        assert!(b.handle(&pi(), "smart.set", json!({"on": true, "model": "gpt-x", "keep": 20})).await.is_err(), "needs a sign-in");
        b.set_setting("smart", &json!({"on": true, "model": "gpt-x", "keep": 20}).to_string());
        assert_eq!(b.smart_model("operator"), None, "no sign-in, no plan");
        b.accounts.test_add_chatgpt();
        assert_eq!(b.smart_model("operator").as_deref(), Some("gpt-x"));
        assert_eq!(b.smart_model("watcher"), None);
        let plan = |used: i64, at: f64| b.set_setting("plan_usage", &json!({"at": at, "limits": {"primary": {"usedPercent": 10}, "secondary": {"usedPercent": used}}}).to_string());
        plan(85, now());
        assert_eq!(b.smart_model("operator"), None, "only 15% left");
        plan(85, now() - 9000.0);
        assert!(b.smart_model("operator").is_some(), "an old reading does not block");
        plan(50, now());
        assert!(b.smart_model("operator").is_some());
        b.smart_refused("limit");
        assert_eq!(b.smart_model("operator"), None);
    }

    #[test] fn spending_is_added_up_per_model() {
        let b = test_broker();
        for c in [0.1, 0.2] { b.store.log("t", "llm", &json!({"model": "a", "usage": {"cost": c}})); }
        b.store.log("t", "llm", &json!({"model": "b", "usage": {}}));
        let r = b.spent(0.0);
        assert_eq!((&r[0]["model"], &r[0]["calls"], &r[1]["cost"]), (&json!("a"), &json!(2), &json!(0.0)));
        assert!((r[0]["cost"].as_f64().unwrap() - 0.3).abs() < 1e-9);
    }
}
