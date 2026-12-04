//! One budget per task, shared by the whole task tree (the lead, its helpers, the browser agent):
//! tool calls, minutes and gateway dollars. A chat question gets a small one; deep research only
//! when the human asks for it. When it runs out, the agent answers with what it has and asks
//! whether to keep going. Also the web search tool, so finding things costs one call, not 50 pages.
use crate::broker::Broker;
use crate::store::now;
use anyhow::{bail, Context};
use rusqlite::params;
use serde_json::{json, Value};
use std::time::Duration;

/// Fallback model for search when no cheap role is on the gateway.
pub const SEARCH_MODEL: &str = "deepseek/deepseek-v4.1-flash-1017";
/// (tool calls, minutes, dollars) for a normal task and for research.
const CHAT: (u64, u64, f64) = (30, 5, 0.50);
const RESEARCH: (u64, u64, f64) = (200, 30, 3.00);

fn n(v: &Value, k: &str, d: f64) -> f64 { v[k].as_f64().filter(|x| *x > 0.0).unwrap_or(d) }

impl Broker {
    /// The human's limits (setting `budget`: {off, chat: {tools, minutes, dollars}, research: {...}}), or the defaults.
    pub fn budget_limits(&self, research: bool) -> Value {
        let v: Value = serde_json::from_str(&self.setting("budget")).unwrap_or(json!({}));
        let (d, k) = if research { (RESEARCH, "research") } else { (CHAT, "chat") };
        json!({"tools": n(&v[k], "tools", d.0 as f64) as u64, "minutes": n(&v[k], "minutes", d.1 as f64), "dollars": n(&v[k], "dollars", d.2)})
    }

    /// What a task has used so far and whether it is over its budget.
    pub fn task_budget(&self, id: &str) -> anyhow::Result<Value> {
        let t = self.store.task(id).context("no such task")?;
        let row = self.store.one("SELECT sum(kind='tool_call') tools, sum(CASE WHEN kind='llm' THEN coalesce(json_extract(data,'$.usage.cost'),0.0) ELSE 0 END) cost,
            max(kind='research') research FROM task_log WHERE task_id=?", params![id]).unwrap_or(json!({}));
        // a background helper is long work by design; research only when the human asked
        let research = row["research"].as_i64() == Some(1) || !t["parent"].as_str().unwrap_or("").is_empty();
        let limits = self.budget_limits(research);
        let (tools, cost) = (row["tools"].as_u64().unwrap_or(0), row["cost"].as_f64().unwrap_or(0.0));
        let minutes = (now() - t["created"].as_f64().unwrap_or(now()) - self.waited(id)).max(0.0) / 60.0;
        let off = serde_json::from_str::<Value>(&self.setting("budget")).map(|v| v["off"] == true).unwrap_or(false);
        let over = if off { String::new() }
            else if tools >= limits["tools"].as_u64().unwrap_or(0) { format!("{tools} tool calls") }
            else if minutes >= limits["minutes"].as_f64().unwrap_or(0.0) { format!("{} minutes", minutes.round()) }
            else if cost >= limits["dollars"].as_f64().unwrap_or(0.0) { format!("${cost:.2} of model and search costs") }
            else { String::new() };
        Ok(json!({"tools": tools, "minutes": (minutes * 10.0).round() / 10.0, "cost": cost, "research": research, "limits": limits, "over": over}))
    }

    /// Seconds the task spent waiting for the human's approval (from each request to its next step): not its time.
    fn waited(&self, id: &str) -> f64 {
        let asked = self.store.q("SELECT created FROM approvals WHERE task_id=?", params![id]);
        asked.iter().filter_map(|a| a["created"].as_f64()).map(|c| {
            let next = self.store.one("SELECT min(ts) ts FROM task_log WHERE task_id=? AND ts>?", params![id, c]).and_then(|r| r["ts"].as_f64());
            next.unwrap_or_else(now) - c
        }).sum()
    }

    /// Tell the page what the task has used (after each model call).
    pub fn emit_spent(&self, id: &str) {
        if let Ok(b) = self.task_budget(id) { self.emit(json!({"event": "task_event", "id": id, "kind": "spent", "data": b})); }
    }

    /// Other work running in this task's chat right now (other turns, background helpers), with its latest step,
    /// so a new turn can talk about it instead of guessing.
    pub fn chat_working(&self, tid: &str) -> anyhow::Result<Value> {
        let me = self.store.task(tid).context("no such task")?;
        let rows = self.store.q("SELECT id,created,status,source,role,parent,substr(prompt,1,160) task FROM tasks
            WHERE chat_id=? AND id<>? AND status IN ('queued','running','approval') ORDER BY created LIMIT 8", params![me["chat_id"].as_str().unwrap_or(""), tid]);
        Ok(json!(rows.into_iter().map(|mut r| {
            let id = r["id"].as_str().unwrap_or("").to_string();
            let last = self.store.one("SELECT data FROM task_log WHERE task_id=? AND kind='tool_call' ORDER BY ts DESC LIMIT 1", params![id])
                .and_then(|l| serde_json::from_str::<Value>(l["data"].as_str().unwrap_or("")).ok()).map(|d| d["tool"].clone()).unwrap_or(Value::Null);
            r["last_tool"] = last;
            if let Ok(b) = self.task_budget(&id) { r["steps"] = b["tools"].clone(); r["minutes"] = b["minutes"].clone(); }
            r
        }).collect::<Vec<_>>()))
    }

    /// The bigger budget, only for a task the human started (the agent says why).
    pub fn task_research(&self, id: &str, why: &str) -> anyhow::Result<Value> {
        let t = self.store.task(id).context("no such task")?;
        if !["human", "web", "cli", "card", "voice"].contains(&t["source"].as_str().unwrap_or("")) { bail!("research mode is only for a request from the human"); }
        if self.task_budget(id)?["research"] != true {
            self.store.log(id, "research", &json!({"why": why.chars().take(300).collect::<String>()}));
        }
        Ok(json!({"ok": true, "limits": self.budget_limits(true)}))
    }

    /// The model search runs on: the watcher's or the researcher's when it is on the gateway (never GPT or Claude).
    fn search_model(&self) -> String {
        for role in ["watcher", "researcher"] {
            if let Ok(v) = serde_json::from_str::<Value>(&self.setting(&format!("role:{role}"))) {
                let m = v["model"].as_str().unwrap_or("");
                if v["provider"] == "vercel" && crate::decider::allowed(m) { return m.into(); }
            }
        }
        SEARCH_MODEL.into()
    }

    /// One web search through the gateway: sources with the facts their snippets give, then what is still open.
    pub async fn web_search(&self, task: &str, query: &str, recency: &str) -> anyhow::Result<String> {
        let query = query.trim();
        if query.is_empty() || query.len() > 400 { bail!("give a search query (up to 400 characters)"); }
        let (base, key) = self.gateway().context("web search needs the Vercel AI Gateway key (Settings > Models); use browse instead")?;
        let model = self.search_model();
        let mut config = json!({"max_results": 6, "max_tokens_per_page": 500});
        if ["day", "week", "month", "year"].contains(&recency) { config["search_recency_filter"] = json!(recency); }
        let body = json!({"model": model, "reasoning_effort": "low", "messages": [{"role": "user", "content": format!(
            "Search the web once for: {query}\nReply with the results only, one line each: title - url - the facts in the snippet that matter (numbers, dates, names). \
             Then one line starting 'Settled:' with what the snippets settle, or 'Open:' with which page would need to be read. Do not add anything from memory.")}],
            "tools": [{"type": "vercel:perplexity_search", "config": config}]});
        let r = self.ctx.http_no_redirect.post(format!("{base}/chat/completions")).bearer_auth(key).json(&body).timeout(Duration::from_secs(90))
            .send().await.map_err(|e| e.without_url()).context("search request failed")?;
        let status = r.status();
        let v: Value = serde_json::from_str(&crate::tools::sys::limited_body(r, 4 << 20).await.0).context("unexpected answer from the gateway")?;
        if !status.is_success() { bail!("search failed: {status} {}", v["error"].to_string().chars().take(300).collect::<String>()); }
        if !task.is_empty() {
            self.store.log(task, "llm", &json!({"role": "search", "model": model, "usage": v["usage"]}));
            self.emit_spent(task);
        }
        Ok(v["choices"][0]["message"]["content"].as_str().unwrap_or("").trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use crate::broker::Caller;
    use serde_json::json;

    #[tokio::test]
    async fn budget_is_shared_and_research_is_asked_for() {
        let b = crate::broker::test_broker();
        let t = b.handle(&Caller::Human("pi".into()), "task.submit", json!({"prompt": "find the cheapest endpoint"})).await.unwrap();
        let id = t["id"].as_str().unwrap();
        // every tool call of the tree counts, and gateway costs add up
        for _ in 0..29 { b.store.log(id, "tool_call", &json!({"tool": "browser_open"})); }
        b.store.log(id, "llm", &json!({"model": "m", "usage": {"cost": 0.2}}));
        let r = b.task_budget(id).unwrap();
        assert_eq!((r["tools"].as_u64(), r["over"].as_str()), (Some(29), Some("")));
        b.store.log(id, "tool_call", &json!({"tool": "browser_open"}));
        assert_eq!(b.task_budget(id).unwrap()["over"], "30 tool calls");
        // the brain may not take the bigger budget for a task the human did not start
        let other = b.handle(&Caller::Human("pi".into()), "task.submit", json!({"prompt": "triage"})).await.unwrap();
        b.store.exec("UPDATE tasks SET source='triage' WHERE id=?", rusqlite::params![other["id"].as_str().unwrap()]);
        assert!(b.task_research(other["id"].as_str().unwrap(), "x").is_err());
        b.task_research(id, "the human asked for a deep dive").unwrap();
        let r = b.task_budget(id).unwrap();
        assert_eq!((r["research"].as_bool(), r["over"].as_str(), r["limits"]["tools"].as_u64()), (Some(true), Some(""), Some(200)));
        // dollars count too
        for _ in 0..15 { b.store.log(id, "llm", &json!({"model": "m", "usage": {"cost": 0.2}})); }
        assert!(b.task_budget(id).unwrap()["over"].as_str().unwrap().contains("$3.20"));
        // waiting for an approval is not the task's time
        b.store.exec("UPDATE tasks SET created=created-3600 WHERE id=?", rusqlite::params![id]);
        b.store.exec("INSERT INTO approvals(id,created,task_id,tool,args,reason,status) VALUES('a1',?,?,'shell','{}','','allowed')", rusqlite::params![crate::store::now() - 3590.0, id]);
        b.store.log(id, "tool_call", &json!({"tool": "shell"}));
        assert!(b.task_budget(id).unwrap()["minutes"].as_f64().unwrap() < 1.0);
        // the human's own limits win
        b.set_setting("budget", &json!({"chat": {"tools": 5}}).to_string());
        assert_eq!(b.budget_limits(false)["tools"], 5);
        assert_eq!(b.budget_limits(false)["dollars"], 0.5);
        // a new turn sees the other work in its chat
        let next = b.handle(&Caller::Human("pi".into()), "task.submit", json!({"prompt": "and what about fal?"})).await.unwrap();
        let w = b.chat_working(next["id"].as_str().unwrap()).unwrap();
        let row = w.as_array().unwrap().iter().find(|r| r["id"] == json!(id)).unwrap();
        assert_eq!((&row["last_tool"], &row["task"]), (&json!("shell"), &json!("find the cheapest endpoint")));
        // and the human can switch it off
        b.set_setting("budget", &json!({"off": true}).to_string());
        assert_eq!(b.task_budget(id).unwrap()["over"], "");
    }
}
