//! An optional decision model in front of the watcher. A decision model writes no text: given an
//! input and typed questions it returns calibrated probabilities (0.8 means right about 80% of the
//! time), priced by what it reads. Each system event is scored "does the owner need to hear this?".
//!   off    - only the watcher model decides (default; events are not sent to the decider)
//!   shadow - the decider scores every batch, the watcher still decides; both are logged and
//!            Settings shows how often they agree
//!   on     - events the decider is sure are noise are dropped; sure-yes and unsure ones go to the
//!            watcher, which writes the message. If the decider fails, the watcher gets everything.
use crate::broker::Broker;
use crate::store::now;
use anyhow::{bail, Context};
use serde_json::{json, Value};
use std::time::Duration;

pub const MODES: &[&str] = &["off", "shadow", "on"];
pub const DEFAULT_MODEL: &str = "perplexity/pplx-decider-flash-v1.3";
/// At least this likely to matter: the decider says "tell them".
const THRESHOLD: f64 = 0.5;
/// Below this the decider is sure it is noise; between the two it is unsure and the watcher looks.
const SURE_NO: f64 = 0.35;
const MAX_LOG: usize = 200;
/// Questions per call on the gateway.
const MAX_QUESTIONS: usize = 20;
const QUESTION: &str = "Should the owner of this home computer be told about this system event now? Yes for failures, security problems, a nearly full disk, overheating, or a new device they likely plugged in themselves; no for routine noise.";

fn s<'a>(v: &'a Value, k: &str) -> &'a str { v[k].as_str().unwrap_or("") }
/// Models that may be picked: decision models, never GPT or Claude (those do not go through the gateway).
pub fn allowed(model: &str) -> bool {
    !model.is_empty() && !crate::llm::gateway_forbidden("https://ai-gateway.vercel.sh/v1", model) && model.len() < 120
        && model.chars().all(|c| c.is_ascii_alphanumeric() || "/-._:".contains(c))
}

impl Broker {
    /// `mode`: the watcher gate; `route`: sort each message from the human into a level (budget.rs).
    pub fn decider(&self) -> Value {
        let v: Value = serde_json::from_str(&self.setting("decider")).unwrap_or(json!({}));
        json!({"mode": if MODES.contains(&s(&v, "mode")) { s(&v, "mode") } else { "off" }, "model": if s(&v, "model").is_empty() { DEFAULT_MODEL } else { s(&v, "model") },
               "route": v["route"] == true})
    }
    pub fn decider_set(&self, p: &Value) -> anyhow::Result<Value> {
        let mut v = self.decider();
        if let Some(m) = p["mode"].as_str() { if !MODES.contains(&m) { bail!("mode is off, shadow or on"); } v["mode"] = json!(m); }
        if let Some(m) = p["model"].as_str() { if !allowed(m) { bail!("pick a decision model (GPT and Claude models are not used through the gateway)"); } v["model"] = json!(m); }
        if let Some(r) = p["route"].as_bool() { v["route"] = json!(r); }
        if (v["mode"] != "off" || v["route"] == true) && !self.provider_ready("vercel") { bail!("the decider runs on Vercel AI Gateway: add its key under Providers first"); }
        self.set_setting("decider", &v.to_string());
        Ok(v)
    }

    pub(crate) fn gateway(&self) -> anyhow::Result<(String, String)> {
        let p = self.cfg.get("providers.vercel").cloned().unwrap_or(json!({}));
        let key = self.keys.read().unwrap().get(s(&p, "key_env")).cloned().filter(|k| !k.is_empty()).context("no Vercel AI Gateway key")?;
        Ok((s(&p, "base_url").trim_end_matches('/').to_string(), key))
    }

    /// The decision models the gateway offers, cheapest first: [{id, name, price}] (price per million input tokens).
    pub async fn decider_models(&self) -> anyhow::Result<Value> {
        let (base, _) = self.gateway().unwrap_or(("https://ai-gateway.vercel.sh/v1".into(), String::new()));
        let r = self.ctx.http_no_redirect.get(format!("{base}/models")).timeout(Duration::from_secs(15)).send().await.map_err(|e| e.without_url())?;
        let v: Value = serde_json::from_str(&crate::tools::sys::limited_body(r, 8 << 20).await.0).context("unexpected answer from the gateway")?;
        let mut rows: Vec<Value> = v["data"].as_array().into_iter().flatten().filter(|m| m["type"] == "evaluation" && allowed(s(m, "id"))).map(|m| {
            let per_token: f64 = s(&m["pricing"], "input").parse().unwrap_or(0.0);
            // some are priced per call instead of per token
            let per_call: f64 = s(&m["pricing"], "request").parse().unwrap_or(0.0);
            json!({"id": m["id"], "name": m["name"], "price": (per_token * 1e6 * 1000.0).round() / 1000.0, "per_call": per_call})
        }).collect();
        rows.sort_by(|a, b| a["price"].as_f64().partial_cmp(&b["price"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
        Ok(json!(rows))
    }

    /// For each event, the probability that the owner should hear about it.
    async fn decide(&self, model: &str, events: &[String]) -> anyhow::Result<Vec<f64>> {
        let (base, key) = self.gateway()?;
        let mut out = vec![];
        for chunk in events.chunks(MAX_QUESTIONS) {
            let input = chunk.iter().enumerate().map(|(i, e)| format!("Event {}: {e}", i + 1)).collect::<Vec<_>>().join("\n");
            let questions: Vec<Value> = (0..chunk.len()).map(|i| json!({"type": "predicate", "name": format!("e{}", i + 1), "instructions": format!("About event {} only. {QUESTION}", i + 1)})).collect();
            // not zeroDataRetention: no provider of the decision models offers it, so asking for it failed every call
            let body = json!({"model": model, "input": input, "questions": questions});
            let r = self.ctx.http_no_redirect.post(format!("{base}/decisions")).bearer_auth(&key).json(&body).timeout(Duration::from_secs(30)).send().await.map_err(|e| e.without_url())?;
            let st = r.status();
            let v: Value = serde_json::from_str(&crate::tools::sys::limited_body(r, 1 << 20).await.0).unwrap_or_default();
            if !st.is_success() { bail!("the decider answered {}: {}", st.as_u16(), s(&v["error"], "message").chars().take(200).collect::<String>()); }
            for i in 0..chunk.len() {
                let a = v["answers"].as_array().and_then(|a| a.iter().find(|x| s(x, "name") == format!("e{}", i + 1))).cloned().unwrap_or_default();
                // a refusal counts as "tell them": better one message too many than a missed failure
                out.push(a["probability"].as_f64().unwrap_or(1.0).clamp(0.0, 1.0));
            }
        }
        Ok(out)
    }

    /// One choice question: the value picked and how sure the model is (0..1).
    pub async fn decide_choice(&self, model: &str, input: &str, question: &str, choices: Vec<Value>) -> anyhow::Result<(String, f64)> {
        let (base, key) = self.gateway()?;
        if !allowed(model) { bail!("{model} is not used through the gateway"); }
        let body = json!({"model": model, "input": input, "questions": [{"type": "choice", "name": "q", "instructions": question, "choices": choices}]});
        let r = self.ctx.http_no_redirect.post(format!("{base}/decisions")).bearer_auth(&key).json(&body).timeout(Duration::from_secs(15)).send().await.map_err(|e| e.without_url())?;
        let st = r.status();
        let v: Value = serde_json::from_str(&crate::tools::sys::limited_body(r, 1 << 20).await.0).unwrap_or_default();
        if !st.is_success() { bail!("the decider answered {}: {}", st.as_u16(), s(&v["error"], "message").chars().take(200).collect::<String>()); }
        let a = v["answers"].as_array().and_then(|a| a.first()).cloned().unwrap_or_default();
        let choice = a["choice"].as_str().context("the decider gave no choice")?.to_string();
        Ok((choice, a["confidence"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0)))
    }

    /// Run the gate on a batch of events. Returns the events the watcher should look at.
    pub async fn gate_events(&self, events: Vec<String>) -> Vec<String> {
        let cfg = self.decider();
        let mode = s(&cfg, "mode").to_string();
        if mode == "off" || events.is_empty() { return events; }
        let model = s(&cfg, "model").to_string();
        let mut entry = json!({"ts": now(), "model": model, "mode": mode, "events": events.len()});
        let kept = match self.decide(&model, &events).await {
            Ok(p) => {
                let kept: Vec<String> = if mode == "on" { events.iter().zip(&p).filter(|(_, x)| **x >= SURE_NO).map(|(e, _)| e.clone()).collect() } else { events.clone() };
                entry["tell"] = json!(p.iter().any(|x| *x >= THRESHOLD));
                entry["max"] = json!(p.iter().cloned().fold(0.0, f64::max));
                kept
            }
            Err(e) => { entry["error"] = json!(format!("{e:#}").chars().take(200).collect::<String>()); events }
        };
        entry["kept"] = json!(kept.len());
        self.decider_log(entry);
        kept
    }
    /// The watcher turn a logged batch led to, so its verdict can be compared later.
    pub fn decider_link(&self, task: &str) {
        let mut log: Vec<Value> = serde_json::from_str(&self.setting("decider_log")).unwrap_or_default();
        if let Some(last) = log.last_mut() { if last["task"].is_null() && now() - last["ts"].as_f64().unwrap_or(0.0) < 60.0 { last["task"] = json!(task); } }
        self.set_setting("decider_log", &json!(log).to_string());
    }
    fn decider_log(&self, entry: Value) {
        let mut log: Vec<Value> = serde_json::from_str(&self.setting("decider_log")).unwrap_or_default();
        log.push(entry);
        let n = log.len().saturating_sub(MAX_LOG);
        self.set_setting("decider_log", &json!(log[n..]).to_string());
    }

    /// Settings: the choice, and how the decider compared with the watcher.
    pub fn decider_status(&self) -> Value {
        let log: Vec<Value> = serde_json::from_str(&self.setting("decider_log")).unwrap_or_default();
        let (mut compared, mut agreed, mut errors, mut skipped) = (0, 0, 0, 0);
        let mut recent = vec![];
        for e in &log {
            if e["error"].is_string() { errors += 1; }
            if e["kept"] == 0 && e["mode"] == "on" { skipped += 1; }
            let watcher = self.store.task(s(e, "task")).filter(|t| t["status"] == "done").map(|t| !crate::broker::nothing(s(&t, "result")));
            if let (Some(w), Some(d)) = (watcher, e["tell"].as_bool()) { compared += 1; if w == d { agreed += 1; } }
            recent.push(json!({"ts": e["ts"], "events": e["events"], "decider": e["tell"], "watcher": watcher, "error": e["error"]}));
        }
        recent.reverse();
        recent.truncate(10);
        let mut v = self.decider();
        v["stats"] = json!({"batches": log.len(), "compared": compared, "agreed": agreed, "errors": errors, "skipped": skipped});
        v["recent"] = json!(recent);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{test_broker, Caller};
    use axum::{routing::post, Json, Router};

    async fn fake_gateway(p: Vec<f64>) -> String {
        let app = Router::new().route("/v1/decisions", post(move |Json(b): Json<Value>| { let p = p.clone(); async move {
            assert!(b["questions"].as_array().unwrap().len() <= MAX_QUESTIONS);
            Json(json!({"answers": b["questions"].as_array().unwrap().iter().enumerate().map(|(i, q)| json!({"type": "predicate", "name": q["name"], "probability": p[i % p.len()]})).collect::<Vec<_>>()}))
        }})).route("/v1/models", axum::routing::get(|| async { Json(json!({"data": [
            {"id": "perplexity/pplx-decider-flash-v1.3", "name": "Decider Flash", "type": "evaluation", "pricing": {"input": "0.00000001"}},
            {"id": "openai/gpt-6-luna-decisions", "name": "Luna", "type": "evaluation", "pricing": {"input": "0.0000001"}},
            {"id": "liquid/d1.2", "name": "Liquid", "type": "evaluation", "pricing": {"input": "0.00000002"}},
            {"id": "deepseek/flash", "name": "Chat", "type": "language", "pricing": {"input": "0.0000001"}}]})) }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        base
    }

    #[tokio::test] async fn the_decider_is_optional_logged_and_filters_only_when_on() {
        let base = fake_gateway(vec![0.9, 0.1]).await;
        let dir = std::env::temp_dir().join(format!("piagent-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("etc")).unwrap();
        let b = crate::broker::test_broker_with(&dir, &format!("[providers.vercel]\nbase_url = \"{base}\"\n"));
        let events = vec!["piagent-brain failed".to_string(), "usb hub enumerated".to_string()];
        // off by default: nothing leaves the device, everything goes to the watcher
        assert_eq!(b.decider()["mode"], "off");
        assert_eq!(b.gate_events(events.clone()).await, events);
        assert!(b.decider_status()["recent"].as_array().unwrap().is_empty());
        // it needs the gateway key first
        assert!(b.handle(&Caller::Human("pi".into()), "decider.set", json!({"mode": "shadow"})).await.unwrap_err().to_string().contains("key"));
        b.keys.write().unwrap().insert("AI_GATEWAY_API_KEY".into(), "k".into());
        assert!(b.decider_set(&json!({"model": "openai/gpt-6-luna-decisions"})).is_err(), "no GPT through the gateway");
        b.handle(&Caller::Human("pi".into()), "decider.set", json!({"mode": "shadow"})).await.unwrap();
        assert!(b.handle(&Caller::Brain, "decider.set", json!({"mode": "off"})).await.is_err(), "only the human chooses");
        // shadow: scored and logged, the watcher still gets everything
        assert_eq!(b.gate_events(events.clone()).await, events);
        let t = b.submit("triage", "triage", "watcher", true, false, "", "");
        b.decider_link(s(&t, "id"));
        b.store.exec("UPDATE tasks SET status='done', result='Told them the brain failed.' WHERE id=?", rusqlite::params![s(&t, "id")]);
        let st = b.decider_status();
        assert_eq!((st["stats"]["compared"].clone(), st["stats"]["agreed"].clone(), st["recent"][0]["decider"].clone()), (json!(1), json!(1), json!(true)));
        // on: only what matters reaches the watcher
        b.decider_set(&json!({"mode": "on"})).unwrap();
        assert_eq!(b.gate_events(events.clone()).await, vec!["piagent-brain failed".to_string()]);
        // the model list: decision models only, never GPT, cheapest first
        let m = b.decider_models().await.unwrap();
        assert_eq!(m.as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap()).collect::<Vec<_>>(), ["perplexity/pplx-decider-flash-v1.3", "liquid/d1.2"]);
        assert_eq!(m[0]["price"], 0.01);
        // a failing decider never hides events
        let b2 = crate::broker::test_broker_with(&dir, "[providers.vercel]\nbase_url = \"http://127.0.0.1:9/v1\"\n");
        b2.keys.write().unwrap().insert("AI_GATEWAY_API_KEY".into(), "k".into());
        assert_eq!(b2.gate_events(events.clone()).await, events);
        assert!(b2.decider_status()["recent"][0]["error"].is_string());
        let _ = test_broker;
    }
}
