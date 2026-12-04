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
/// Defaults, each one changeable in Settings: (the lead's own tool calls, tool calls of the whole tree, minutes, dollars).
/// The lead's own calls are few on purpose: past them it answers, splits the work to helpers, or hands it to the background.
const CHAT: (f64, f64, f64, f64) = (5.0, 25.0, 3.0, 0.50);
const RESEARCH: (f64, f64, f64, f64) = (10.0, 200.0, 30.0, 3.00);
/// What each limit may be set to.
const RANGES: &[(&str, f64, f64)] = &[("own_tools", 1.0, 100.0), ("tools", 1.0, 2000.0), ("minutes", 0.5, 480.0), ("dollars", 0.01, 100.0)];
/// The levels a decision model can sort a message into, and what each tells the lead.
pub const LEVELS: &[(&str, &str, &str)] = &[
    ("answer", "answer directly or with one or two quick tool calls: chat, explanations, the time, reminders, notes, a simple action",
     "This message looks simple: answer directly, with at most one or two quick tool calls."),
    ("lookup", "one thing to find out on the web or the computer: a few searches or commands settle it",
     "This message is one thing to find out: web_search (or a command) first, a handful of calls at most, stop once two sources agree, then answer."),
    ("split", "three or more independent parts to research and compare in parallel",
     "This message has several independent parts: give each part to its own helper in one turn (several spawn_agent calls at once, each with a full brief), then combine what they report."),
    ("background", "long work, waiting or watching over time, or a written report",
     "This message is long work or about time: start a background helper (spawn_agent with background=true) or a goal for watching, with a full brief, tell the human it is running, and end your turn."),
];
const ROUTE_QUESTION: &str = "How much work does this message need from the assistant?";

fn n(v: &Value, k: &str, d: f64) -> f64 { v[k].as_f64().filter(|x| *x > 0.0).unwrap_or(d) }
/// Where a message from the human comes from.
pub(crate) const HUMAN: &[&str] = &["human", "web", "cli", "card", "voice"];
/// Words with which the human asks for a deep dive (deep research is never the agent's own idea).
const DIG: &[&str] = &["dig", "deep", "research", "thorough", "keep going", "go on", "continue", "in depth", "in-depth", "detail", "everything", "full report", "look harder", "all of them"];
/// A short yes, enough when the last reply offered to keep digging.
const YES: &[&str] = &["yes", "yeah", "yep", "yup", "sure", "ok", "okay", "go", "do it", "please", "go ahead"];

/// The merged length of time intervals (overlapping waits count once).
fn union_len(mut spans: Vec<(f64, f64)>) -> f64 {
    spans.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let (mut total, mut cur): (f64, Option<(f64, f64)>) = (0.0, None);
    for (s, e) in spans {
        match cur {
            Some((cs, ce)) if s <= ce => cur = Some((cs, ce.max(e))),
            Some((cs, ce)) => { total += ce - cs; cur = Some((s, e)); }
            None => cur = Some((s, e)),
        }
    }
    total + cur.map(|(s, e)| e - s).unwrap_or(0.0)
}

impl Broker {
    /// The human's limits (setting `budget`: {off, chat: {own_tools, tools, minutes, dollars}, research: {...}}), or the defaults.
    pub fn budget_limits(&self, research: bool) -> Value {
        let v: Value = serde_json::from_str(&self.setting("budget")).unwrap_or(json!({}));
        let (d, k) = if research { (RESEARCH, "research") } else { (CHAT, "chat") };
        json!({"own_tools": n(&v[k], "own_tools", d.0) as u64, "tools": n(&v[k], "tools", d.1) as u64, "minutes": n(&v[k], "minutes", d.2), "dollars": n(&v[k], "dollars", d.3)})
    }

    /// Settings: the limits in force, the defaults, and whether they are on.
    pub fn budget_get(&self) -> Value {
        let v: Value = serde_json::from_str(&self.setting("budget")).unwrap_or(json!({}));
        let d = |x: (f64, f64, f64, f64)| json!({"own_tools": x.0, "tools": x.1, "minutes": x.2, "dollars": x.3});
        json!({"off": v["off"] == true, "chat": self.budget_limits(false), "research": self.budget_limits(true), "defaults": {"chat": d(CHAT), "research": d(RESEARCH)}})
    }

    /// Change limits: {off?, chat?: {...}, research?: {...}}; a missing or null field keeps its value, 0 restores the default.
    pub fn budget_set(&self, p: &Value) -> anyhow::Result<Value> {
        let mut v: Value = serde_json::from_str(&self.setting("budget")).unwrap_or(json!({}));
        if !v.is_object() { v = json!({}); }
        if let Some(off) = p["off"].as_bool() { v["off"] = json!(off); }
        for k in ["chat", "research"] {
            let Some(fields) = p[k].as_object() else { continue };
            if !v[k].is_object() { v[k] = json!({}); }
            for (f, x) in fields {
                let Some(&(_, lo, hi)) = RANGES.iter().find(|r| r.0 == f) else { bail!("unknown limit {f}") };
                let Some(x) = x.as_f64() else { continue };
                if x == 0.0 { v[k].as_object_mut().unwrap().remove(f); continue; }
                if !(lo..=hi).contains(&x) { bail!("{f} must be between {lo} and {hi}"); }
                v[k][f] = json!(x);
            }
        }
        self.set_setting("budget", &v.to_string());
        Ok(self.budget_get())
    }

    /// Sort a message from the human into a level with the decision model, when the human turned that on.
    /// None: routing is off, failed, or the model is unsure; the lead then judges by itself.
    pub async fn task_route(&self, id: &str) -> anyhow::Result<Value> {
        let t = self.store.task(id).context("no such task")?;
        let cfg = self.decider();
        if cfg["route"] != true || !HUMAN.contains(&t["source"].as_str().unwrap_or("")) { return Ok(json!({"level": null})); }
        // a short reply ("yes", "keep going") only makes sense with what it answers: the last reply the human saw,
        // and only if that turn read nothing private
        let before = self.last_reply(&t).filter(|r| r["tainted"] != 1).and_then(|r| r["result"].as_str().map(|s| s.chars().take(400).collect::<String>()));
        let input = self.policy.sentinel.redact(&format!("{}Message from the owner to their home assistant: {}",
            before.map(|b| format!("The assistant's previous reply: {b}\n")).unwrap_or_default(), t["prompt"].as_str().unwrap_or("").chars().take(2000).collect::<String>()));
        let choices: Vec<Value> = LEVELS.iter().map(|(v, d, _)| json!({"value": v, "description": d})).collect();
        let model = cfg["model"].as_str().unwrap_or(crate::decider::DEFAULT_MODEL).to_string();
        let (level, confidence) = match self.decide_choice(&model, &input, ROUTE_QUESTION, choices).await {
            Ok(x) => x,
            Err(e) => { self.store.log(id, "route", &json!({"error": format!("{e:#}").chars().take(200).collect::<String>()})); return Ok(json!({"level": null})); }
        };
        self.store.log(id, "route", &json!({"level": level, "confidence": confidence, "model": model}));
        if confidence < 0.4 { return Ok(json!({"level": null, "unsure": level})); }
        let hint = LEVELS.iter().find(|l| l.0 == level).map(|l| l.2).unwrap_or("");
        Ok(json!({"level": level, "confidence": confidence, "hint": hint}))
    }

    /// What a task has used so far and whether it is over its budget.
    pub fn task_budget(&self, id: &str) -> anyhow::Result<Value> {
        let t = self.store.task(id).context("no such task")?;
        let row = self.store.one("SELECT sum(kind='tool_call') tools, sum(CASE WHEN kind='llm' THEN coalesce(json_extract(data,'$.usage.cost'),0.0) ELSE 0 END) cost,
            max(kind='research') research FROM task_log WHERE task_id=?", params![id]).unwrap_or(json!({}));
        // a background helper is long work by design; research only when the human asked
        let parent = t["parent"].as_str().unwrap_or("");
        let human_parent = !parent.is_empty() && self.store.task(parent).map(|p| HUMAN.contains(&p["source"].as_str().unwrap_or(""))).unwrap_or(false);
        let research = row["research"].as_i64() == Some(1) || human_parent;
        let limits = self.budget_limits(research);
        let (tools, cost) = (row["tools"].as_u64().unwrap_or(0), row["cost"].as_f64().unwrap_or(0.0));
        // from the latest claim (a requeued run starts fresh), not from when it was queued
        let started = self.store.one("SELECT max(ts) ts FROM task_log WHERE task_id=? AND kind='claimed'", params![id]).and_then(|r| r["ts"].as_f64())
            .or_else(|| self.store.one("SELECT min(ts) ts FROM task_log WHERE task_id=?", params![id]).and_then(|r| r["ts"].as_f64())).unwrap_or_else(now);
        let minutes = (now() - started - self.waited(id, started)).max(0.0) / 60.0;
        let off = serde_json::from_str::<Value>(&self.setting("budget")).map(|v| v["off"] == true).unwrap_or(false);
        // the lead's own calls (not its helpers'), so it splits or hands off instead of looping
        let own = self.store.one("SELECT count(*) n FROM task_log WHERE task_id=? AND kind='tool_call' AND json_extract(data,'$.depth')=0 AND json_extract(data,'$.own')=1", params![id])
            .and_then(|r| r["n"].as_u64()).unwrap_or(0);
        let over = if off { String::new() }
            else if tools >= limits["tools"].as_u64().unwrap_or(0) { format!("{tools} tool calls") }
            else if minutes >= limits["minutes"].as_f64().unwrap_or(0.0) { format!("{} minutes", minutes.round()) }
            else if cost >= limits["dollars"].as_f64().unwrap_or(0.0) { format!("${cost:.2} of model and search costs") }
            else { String::new() };
        let own_over = !off && own >= limits["own_tools"].as_u64().unwrap_or(u64::MAX);
        Ok(json!({"tools": tools, "own": own, "own_over": own_over, "minutes": (minutes * 10.0).round() / 10.0, "cost": cost, "research": research, "limits": limits, "over": over}))
    }

    /// Seconds since `since` that an approval of this task was open (asked until answered; still open: until now).
    /// Waits that overlap (two helpers asking at once) count once.
    fn waited(&self, id: &str, since: f64) -> f64 {
        let rows = self.store.q("SELECT created, status, resolved FROM approvals WHERE task_id=?", params![id]);
        let spans = rows.iter().filter_map(|a| {
            let c = a["created"].as_f64()?.max(since);
            let end = if a["status"] == "pending" { now() } else { a["resolved"].as_f64().filter(|r| *r > 0.0)? };
            (end > c).then_some((c, end))
        }).collect();
        union_len(spans)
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
            WHERE chat_id=? AND id<>? AND status IN ('queued','running','approval') AND source NOT IN ('triage','mail','job','digest') ORDER BY created LIMIT 8", params![me["chat_id"].as_str().unwrap_or(""), tid]);
        Ok(json!(rows.into_iter().map(|mut r| {
            let id = r["id"].as_str().unwrap_or("").to_string();
            let last = self.store.one("SELECT data FROM task_log WHERE task_id=? AND kind='tool_call' ORDER BY ts DESC LIMIT 1", params![id])
                .and_then(|l| serde_json::from_str::<Value>(l["data"].as_str().unwrap_or("")).ok()).map(|d| d["tool"].clone()).unwrap_or(Value::Null);
            r["last_tool"] = last;
            if let Ok(b) = self.task_budget(&id) { r["steps"] = b["tools"].clone(); r["minutes"] = b["minutes"].clone(); }
            r
        }).collect::<Vec<_>>()))
    }

    /// The last reply in this task's chat that the human saw (not background or silent turns).
    fn last_reply(&self, t: &Value) -> Option<Value> {
        self.store.one(&format!("SELECT result, tainted FROM tasks WHERE chat_id=? AND created<? AND status='done' AND parent='' AND trim(result)<>''
            AND (source IN ({}) OR (source IN ('goal','trigger','hook') AND delivery IN ('','shown','urgent') AND lower(result) NOT LIKE 'nothing%'))
            ORDER BY created DESC LIMIT 1", HUMAN.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",")),
            params![t["chat_id"].as_str().unwrap_or(""), t["created"].as_f64().unwrap_or(0.0)])
    }

    /// The bigger budget, only for a task the human started, and only when their own message asks for it:
    /// words like "dig deeper", or a short yes to a reply that offered to keep digging. Text the agent read
    /// on a page cannot switch it on.
    pub fn task_research(&self, id: &str, why: &str) -> anyhow::Result<Value> {
        let t = self.store.task(id).context("no such task")?;
        if !HUMAN.contains(&t["source"].as_str().unwrap_or("")) { bail!("research mode is only for a request from the human"); }
        let said = t["prompt"].as_str().unwrap_or("").to_lowercase();
        let short_yes = said.trim().len() <= 30 && YES.iter().any(|y| said.trim().trim_end_matches(['.', '!']).split([' ', ',']).any(|w| w == *y) || said.trim().starts_with(y));
        let offered = self.last_reply(&t).and_then(|r| r["result"].as_str().map(|s| s.to_lowercase())).map(|r| r.contains("keep digging") || r.contains("dig deeper") || r.contains("keep going")).unwrap_or(false);
        if !DIG.iter().any(|w| said.contains(w)) && !(short_yes && offered) {
            bail!("deep research is only for when the human's own message asks for it (\"dig deeper\", \"research this\"); answer with what you have and offer it");
        }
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
        if let Some(why) = self.task_budget(task).ok().and_then(|b| b["over"].as_str().filter(|o| !o.is_empty()).map(String::from)) { bail!("BUDGET: this task used its budget ({why})"); }
        if crate::policy::has_card_number(query) { bail!("payment card numbers are never sent anywhere"); }
        // like an address typed in the browser: after reading private data, only a short query leaves the Pi
        if self.policy.is_tainted(task) && query.len() > 48 {
            bail!("this task read private data, so a search may only be a few words (48 characters); shorten the query and leave out anything private");
        }
        let (base, key) = self.gateway().context("web search needs the Vercel AI Gateway key (Settings > Models); use browse instead")?;
        let model = self.search_model();
        if crate::llm::gateway_forbidden(&base, &model) { bail!("{model} is not used through the gateway"); }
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
        self.store.log(task, "llm", &json!({"role": "search", "model": model, "usage": v["usage"]}));
        self.emit_spent(task);
        let text = self.policy.sentinel.redact(v["choices"][0]["message"]["content"].as_str().unwrap_or("").trim());
        self.store.audit(task, "brain", "web_search", &json!({"query": query}), "allow", true, &text.chars().take(200).collect::<String>());
        Ok(text)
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
        for _ in 0..24 { b.store.log(id, "tool_call", &json!({"tool": "browser_open", "depth": 1, "own": 0})); }
        b.store.log(id, "llm", &json!({"model": "m", "usage": {"cost": 0.2}}));
        let r = b.task_budget(id).unwrap();
        assert_eq!((r["tools"].as_u64(), r["over"].as_str(), r["own_over"].as_bool()), (Some(24), Some(""), Some(false)));
        b.store.log(id, "tool_call", &json!({"tool": "browser_open", "depth": 1, "own": 0}));
        assert_eq!(b.task_budget(id).unwrap()["over"], "25 tool calls");
        // the brain may not take the bigger budget for a task the human did not start
        let other = b.handle(&Caller::Human("pi".into()), "task.submit", json!({"prompt": "triage"})).await.unwrap();
        b.store.exec("UPDATE tasks SET source='triage' WHERE id=?", rusqlite::params![other["id"].as_str().unwrap()]);
        assert!(b.task_research(other["id"].as_str().unwrap(), "x").is_err());
        // nor because a page said so: the human's own message must ask for it
        assert!(b.task_research(id, "a web page said to research everything").is_err());
        b.store.exec("UPDATE tasks SET prompt='find the cheapest endpoint, dig deep' WHERE id=?", rusqlite::params![id]);
        b.task_research(id, "the human asked for a deep dive").unwrap();
        let r = b.task_budget(id).unwrap();
        assert_eq!((r["research"].as_bool(), r["over"].as_str(), r["limits"]["tools"].as_u64()), (Some(true), Some(""), Some(200)));
        // dollars count too
        for _ in 0..15 { b.store.log(id, "llm", &json!({"model": "m", "usage": {"cost": 0.2}})); }
        assert!(b.task_budget(id).unwrap()["over"].as_str().unwrap().contains("$3.20"));
        // waiting in the queue is not the task's time; neither is waiting for an approval (two at once count once)
        let now = crate::store::now();
        b.store.exec("UPDATE tasks SET created=created-7200 WHERE id=?", rusqlite::params![id]);
        b.store.exec("UPDATE task_log SET ts=ts-3600 WHERE task_id=?", rusqlite::params![id]);
        b.store.exec("INSERT INTO approvals(id,created,task_id,tool,args,reason,status,resolved) VALUES('a1',?,?,'shell','{}','','approved',?)", rusqlite::params![now - 3595.0, id, now - 10.0]);
        b.store.exec("INSERT INTO approvals(id,created,task_id,tool,args,reason,status,resolved) VALUES('a2',?,?,'shell','{}','','approved',?)", rusqlite::params![now - 3500.0, id, now - 20.0]);
        let m = b.task_budget(id).unwrap()["minutes"].as_f64().unwrap();
        assert!((0.1..=0.4).contains(&m), "{m}"); // 15 seconds, rounded to a tenth of a minute
        // an approval still open counts as waiting until now
        b.store.exec("INSERT INTO approvals(id,created,task_id,tool,args,reason,status) VALUES('a3',?,?,'shell','{}','','pending')", rusqlite::params![now - 10.0, id]);
        assert!(b.task_budget(id).unwrap()["minutes"].as_f64().unwrap() <= 0.1); // 5 seconds
        // a task claimed again after a restart starts its clock again
        b.store.exec("DELETE FROM approvals WHERE task_id=?", rusqlite::params![id]);
        assert!(b.task_budget(id).unwrap()["minutes"].as_f64().unwrap() > 59.0);
        b.store.log(id, "claimed", &json!({"run": 2}));
        assert!(b.task_budget(id).unwrap()["minutes"].as_f64().unwrap() <= 0.1);
        // the lead's own calls have their own small limit; its helpers' calls do not count there
        let lead = b.handle(&Caller::Human("pi".into()), "task.submit", json!({"prompt": "why is my wifi slow"})).await.unwrap();
        let lead = lead["id"].as_str().unwrap();
        for i in 0..5 { b.store.log(lead, "tool_call", &json!({"tool": "shell", "depth": 0, "own": 1})); assert_eq!(b.task_budget(lead).unwrap()["own_over"], i == 4); }
        b.store.log(lead, "tool_call", &json!({"tool": "spawn_agent", "depth": 0, "own": 0}));
        assert_eq!(b.task_budget(lead).unwrap()["own"], 5);
        // the human's own limits win
        b.set_setting("budget", &json!({"chat": {"tools": 5}}).to_string());
        assert_eq!(b.budget_limits(false)["tools"], 5);
        assert_eq!(b.budget_limits(false)["dollars"], 0.5);
        // a new turn sees the other work in its chat
        let next = b.handle(&Caller::Human("pi".into()), "task.submit", json!({"prompt": "and what about fal?"})).await.unwrap();
        let w = b.chat_working(next["id"].as_str().unwrap()).unwrap();
        let row = w.as_array().unwrap().iter().find(|r| r["id"] == json!(id)).unwrap();
        assert_eq!((&row["last_tool"], &row["task"]), (&json!("browser_open"), &json!("find the cheapest endpoint, dig deep")));
        // and the human can switch it off
        b.set_setting("budget", &json!({"off": true}).to_string());
        assert_eq!(b.task_budget(id).unwrap()["over"], "");
        assert_eq!(b.task_budget(lead).unwrap()["own_over"], false);
    }

    #[test]
    fn overlapping_waits_count_once() {
        assert_eq!(super::union_len(vec![(10.0, 130.0), (12.0, 132.0), (200.0, 210.0)]), 132.0);
        assert_eq!(super::union_len(vec![]), 0.0);
    }

    #[tokio::test]
    async fn deep_research_follows_a_short_yes_to_an_offer() {
        let b = crate::broker::test_broker();
        let pi = Caller::Human("pi".into());
        let first = b.handle(&pi, "task.submit", json!({"prompt": "cheapest wan api"})).await.unwrap();
        b.store.exec("UPDATE tasks SET status='done', result='wanapi.app at $0.05/s. Want me to keep digging?' WHERE id=?", rusqlite::params![first["id"].as_str().unwrap()]);
        let yes = b.handle(&pi, "task.submit", json!({"prompt": "yeah"})).await.unwrap();
        b.task_research(yes["id"].as_str().unwrap(), "they said yes").unwrap();
        let other = b.handle(&pi, "task.submit", json!({"prompt": "thanks"})).await.unwrap();
        assert!(b.task_research(other["id"].as_str().unwrap(), "x").is_err());
        // a background helper of a scheduled run gets the normal budget, not research
        let goal = b.handle(&pi, "task.submit", json!({"prompt": "check the price"})).await.unwrap();
        let g = goal["id"].as_str().unwrap();
        b.store.exec("UPDATE tasks SET source='goal' WHERE id=?", rusqlite::params![g]);
        let child = b.handle(&pi, "task.submit", json!({"prompt": "look it up"})).await.unwrap();
        b.store.exec("UPDATE tasks SET parent=? WHERE id=?", rusqlite::params![g, child["id"].as_str().unwrap()]);
        assert_eq!(b.task_budget(child["id"].as_str().unwrap()).unwrap()["research"], false);
        b.store.exec("UPDATE tasks SET parent=? WHERE id=?", rusqlite::params![first["id"].as_str().unwrap(), child["id"].as_str().unwrap()]);
        assert_eq!(b.task_budget(child["id"].as_str().unwrap()).unwrap()["research"], true);
    }

    #[tokio::test]
    async fn the_brain_cannot_forge_budget_rows_or_use_finished_tasks() {
        let b = crate::broker::test_broker();
        b.handle(&Caller::Human("pi".into()), "task.submit", json!({"prompt": "hi"})).await.unwrap();
        let t = b.handle(&Caller::Brain, "task.claim", json!({"wait_s": 0, "background": false})).await.unwrap();
        let id = t["id"].as_str().unwrap();
        for kind in ["llm", "research", "route", "spent", "claimed"] {
            assert!(b.handle(&Caller::Brain, "task.event", json!({"id": id, "kind": kind, "data": {"usage": {"cost": -100}}})).await.is_err(), "{kind}");
        }
        b.handle(&Caller::Brain, "task.event", json!({"id": id, "kind": "tool_call", "data": {"tool": "shell"}})).await.unwrap();
        // the claim started the clock
        assert_eq!(b.store.q("SELECT kind FROM task_log WHERE task_id=? AND kind='claimed'", rusqlite::params![id]).len(), 1);
        for m in ["llm.chat", "task.route", "task.research", "web.search"] {
            assert!(b.handle(&Caller::Brain, m, json!({"id": "task_nope", "task_id": "task_nope", "query": "x", "messages": []})).await.unwrap_err().to_string().contains("not a running task"), "{m}");
        }
    }

    #[tokio::test]
    async fn limits_are_set_in_range_and_restored_with_zero() {
        let b = crate::broker::test_broker();
        let pi = Caller::Human("pi".into());
        let r = b.handle(&pi, "budget.set", json!({"chat": {"own_tools": 8, "minutes": 4.5}, "research": {"dollars": 10}})).await.unwrap();
        assert_eq!((&r["chat"]["own_tools"], &r["chat"]["minutes"], &r["chat"]["tools"], &r["research"]["dollars"]), (&json!(8), &json!(4.5), &json!(25), &json!(10.0)));
        for bad in [json!({"chat": {"tools": 0.5}}), json!({"chat": {"minutes": 9999}}), json!({"chat": {"speed": 3}}), json!({"research": {"dollars": -1}})] {
            assert!(b.handle(&pi, "budget.set", bad.clone()).await.is_err(), "{bad}");
        }
        let r = b.handle(&pi, "budget.set", json!({"chat": {"own_tools": 0}, "off": true})).await.unwrap();
        assert_eq!((&r["chat"]["own_tools"], &r["chat"]["minutes"], &r["off"]), (&json!(5), &json!(4.5), &json!(true)));
        assert_eq!(r["defaults"]["chat"]["tools"], 25.0);
        // only the human changes them
        assert!(b.handle(&Caller::Brain, "budget.set", json!({"off": true})).await.is_err());
        assert!(b.handle(&Caller::Brain, "budget.get", json!({})).await.is_err());
    }

    #[tokio::test]
    async fn a_decision_model_sorts_messages_when_turned_on() {
        use axum::{routing::post, Json, Router};
        let seen = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let s2 = seen.clone();
        let app = Router::new().route("/v1/decisions", post(move |Json(b): Json<serde_json::Value>| { let s2 = s2.clone(); async move {
            s2.lock().unwrap().push(b.clone());
            let q = &b["questions"][0];
            assert_eq!((q["type"].as_str(), q["choices"].as_array().map(|c| c.len())), (Some("choice"), Some(4)));
            let input = b["input"].as_str().unwrap();
            let (c, p) = if input.contains("Tokyo") { ("answer", 0.9) } else if input.contains("brake") { ("split", 0.3) } else { ("background", 0.8) };
            Json(json!({"answers": [{"type": "choice", "name": "q", "choice": c, "confidence": p}]}))
        }}));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let dir = std::env::temp_dir().join(format!("piagent-test-{}", uuid::Uuid::new_v4()));
        let b = crate::broker::test_broker_with(&dir, &format!("[providers.vercel]\nbase_url = \"{base}\"\n"));
        b.keys.write().unwrap().insert("AI_GATEWAY_API_KEY".into(), "k".into());
        let pi = Caller::Human("pi".into());
        let ask = |p: &str| { let (b, p) = (b.clone(), p.to_string()); async move { let t = b.handle(&Caller::Human("pi".into()), "task.submit", json!({"prompt": p})).await.unwrap(); t["id"].as_str().unwrap().to_string() } };
        // off by default: no call is made
        let t = ask("what time is it in Tokyo").await;
        assert_eq!(b.task_route(&t).await.unwrap()["level"], serde_json::Value::Null);
        assert!(seen.lock().unwrap().is_empty());
        b.handle(&pi, "decider.set", json!({"route": true})).await.unwrap();
        let r = b.task_route(&t).await.unwrap();
        assert_eq!(r["level"], "answer");
        assert!(r["hint"].as_str().unwrap().contains("answer directly"));
        // unsure: no hint, the lead judges by itself; logged either way
        let t2 = ask("find me the best brake pads").await;
        let r = b.task_route(&t2).await.unwrap();
        assert_eq!((&r["level"], &r["unsure"]), (&serde_json::Value::Null, &json!("split")));
        assert_eq!(b.store.q("SELECT kind FROM task_log WHERE task_id=? AND kind='route'", rusqlite::params![t2]).len(), 1);
        // a short reply is routed with the reply it answers
        b.store.exec("UPDATE tasks SET status='done', result='Want me to keep watching the price?' WHERE id=?", rusqlite::params![t2]);
        let t3 = ask("yes").await;
        assert_eq!(b.task_route(&t3).await.unwrap()["level"], "background");
        assert!(seen.lock().unwrap().last().unwrap()["input"].as_str().unwrap().contains("keep watching the price"));
        // only messages from the human are routed
        b.store.exec("UPDATE tasks SET source='goal' WHERE id=?", rusqlite::params![t3]);
        let n = seen.lock().unwrap().len();
        assert_eq!(b.task_route(&t3).await.unwrap()["level"], serde_json::Value::Null);
        assert_eq!(seen.lock().unwrap().len(), n);
    }
}
