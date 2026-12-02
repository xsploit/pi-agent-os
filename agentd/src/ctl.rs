//! `agent` command-line client (also `agentd ctl ...`).
use crate::broker::Client;
use serde_json::{json, Value};
use std::time::Duration;

const HELP: &str = "agent - talk to the Pi Agent OS
  agent \"do something\"          ask the agent and wait for the answer
  agent ask -b \"...\"            queue a task without waiting
  agent status | tasks | task <id>
  agent approvals                pending approvals
  agent approve <id> [once|task|always]
  agent deny <id> [note]
  agent goal add \"text\" [--every 30m|3h|1d] [--at HH:MM] [--allow-actions]
  agent goals | goal pause|resume|done <id>
  agent rules | rule-delete <id>
  agent memory | remember <key> <value> | forget <key>
  agent audit [n]";

fn dur(s: &str) -> i64 {
    let (n, u) = s.split_at(s.trim_end_matches(|c: char| c.is_alphabetic()).len());
    let n: i64 = n.parse().unwrap_or(0);
    match u { "m" => n * 60, "h" => n * 3600, "d" => n * 86400, _ => n }
}

fn print(v: &Value) { println!("{}", serde_json::to_string_pretty(v).unwrap_or_default()); }

pub async fn main(args: Vec<String>) -> anyhow::Result<()> {
    // behave like a normal Unix tool when piped into `head` etc.: exit quietly on a closed pipe
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL); }
    let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    if a.is_empty() || a[0] == "-h" || a[0] == "--help" || a[0] == "help" { println!("{HELP}"); return Ok(()); }
    let mut c = Client::connect().await?;
    match a[0] {
        "status" => print(&c.call("status", json!({})).await?),
        "tasks" => {
            for t in c.call("task.list", json!({"limit": 25})).await?.as_array().cloned().unwrap_or_default() {
                println!("{}  {:9} {:8} {}", t["id"].as_str().unwrap_or(""), t["status"].as_str().unwrap_or(""), t["source"].as_str().unwrap_or(""),
                         t["prompt"].as_str().unwrap_or("").replace('\n', " ").chars().take(80).collect::<String>());
            }
        }
        "task" => print(&c.call("task.get", json!({"id": a.get(1).copied().unwrap_or("")})).await?),
        "cancel" => print(&c.call("task.cancel", json!({"id": a.get(1).copied().unwrap_or("")})).await?),
        "approvals" => print(&c.call("approval.list", json!({})).await?),
        "approve" | "deny" => {
            // show the exact frozen action and send its requirement hash with the decision
            let id = a.get(1).copied().unwrap_or("");
            let pending = c.call("approval.list", json!({})).await?;
            let row = pending.as_array().and_then(|v| v.iter().find(|r| r["id"] == id).cloned())
                .ok_or_else(|| anyhow::anyhow!("no pending approval {id}"))?;
            eprintln!("{} {}
  reason: {}", row["tool"].as_str().unwrap_or(""), row["args"].as_str().unwrap_or(""), row["reason"].as_str().unwrap_or(""));
            let (choice, feedback) = if a[0] == "deny" { ("deny", a[2.min(a.len())..].join(" ")) } else {
                (match a.get(2).copied().unwrap_or("once") { "task" => "allow_task", "always" => "allow_always", _ => "allow_once" }, String::new())
            };
            print(&c.call("approval.decide", json!({"id": id, "choice": choice, "requirement": row["requirement"], "feedback": feedback})).await?)
        }
        "goals" => print(&c.call("goal.list", json!({})).await?),
        "goal" => match a.get(1).copied().unwrap_or("") {
            "add" => {
                let text = a.get(2).copied().unwrap_or("");
                let mut every = 0; let mut at = ""; let mut allow = false;
                let mut i = 3;
                while i < a.len() {
                    match a[i] { "--every" => { every = dur(a.get(i + 1).copied().unwrap_or("0")); i += 1; }
                                 "--at" => { at = a.get(i + 1).copied().unwrap_or(""); i += 1; }
                                 "--allow-actions" => allow = true, _ => {} }
                    i += 1;
                }
                print(&c.call("goal.add", json!({"text": text, "every_s": every, "at": at, "allow_actions": allow})).await?)
            }
            s @ ("pause" | "resume" | "done") => {
                let st = match s { "pause" => "paused", "resume" => "active", _ => "done" };
                print(&c.call("goal.set", json!({"id": a.get(2).copied().unwrap_or(""), "status": st})).await?)
            }
            _ => println!("{HELP}"),
        },
        "rules" => print(&c.call("rules.list", json!({})).await?),
        "rule-delete" => print(&c.call("rules.delete", json!({"id": a.get(1).copied().unwrap_or("")})).await?),
        "memory" => print(&c.call("memory.all", json!({})).await?),
        "remember" => print(&c.call("memory.set", json!({"key": a.get(1).copied().unwrap_or(""), "value": a[2.min(a.len())..].join(" "), "source": "human"})).await?),
        "forget" => print(&c.call("memory.delete", json!({"key": a.get(1).copied().unwrap_or("")})).await?),
        "audit" => {
            let n: i64 = a.get(1).and_then(|x| x.parse().ok()).unwrap_or(30);
            for r in c.call("audit.tail", json!({"limit": n})).await?.as_array().cloned().unwrap_or_default().iter().rev() {
                println!("{:.0} {:18} {:16} {:14} ok={} {}", r["ts"].as_f64().unwrap_or(0.0), r["caller"].as_str().unwrap_or(""), r["tool"].as_str().unwrap_or(""),
                         r["decision"].as_str().unwrap_or(""), r["ok"], r["summary"].as_str().unwrap_or("").replace('\n', " ").chars().take(60).collect::<String>());
            }
        }
        _ => {
            let (bg, prompt) = if a[0] == "ask" {
                if a.get(1) == Some(&"-b") { (true, a[2..].join(" ")) } else { (false, a[1..].join(" ")) }
            } else { (false, a.join(" ")) };
            let t = c.call("task.submit", json!({"prompt": prompt, "source": "cli"})).await?;
            let id = t["id"].as_str().unwrap_or("").to_string();
            if bg { println!("{id}"); return Ok(()); }
            eprintln!("… {id}");
            let mut seen = 0usize;
            loop {
                let g = c.call("task.get", json!({"id": id})).await?;
                let log = g["log"].as_array().cloned().unwrap_or_default();
                for e in log.iter().skip(seen) {
                    let d: Value = serde_json::from_str(e["data"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
                    match e["kind"].as_str().unwrap_or("") {
                        "tool_call" => eprintln!("  → {} {}", d["tool"].as_str().unwrap_or(""), d["args"].to_string().chars().take(100).collect::<String>()),
                        "thought" => eprintln!("  · {}", d["text"].as_str().unwrap_or("").chars().take(160).collect::<String>()),
                        "escalated" => eprintln!("  ↑ escalated to {}", d["to"].as_str().unwrap_or("")),
                        "review" => eprintln!("  ✓ review: {}", d["verdict"]),
                        _ => {}
                    }
                }
                seen = log.len();
                let st = g["task"]["status"].as_str().unwrap_or("");
                if ["done", "failed", "cancelled"].contains(&st) {
                    println!("{}", g["task"]["result"].as_str().unwrap_or(""));
                    if st != "done" { std::process::exit(1); }
                    break;
                }
                for p in c.call("approval.list", json!({})).await?.as_array().cloned().unwrap_or_default() {
                    if p["task_id"] == json!(id) { eprintln!("  ! needs approval {}: {} — run: agent approve {} | agent deny {}", p["id"].as_str().unwrap_or(""), p["reason"].as_str().unwrap_or(""), p["id"].as_str().unwrap_or(""), p["id"].as_str().unwrap_or("")); }
                }
                tokio::time::sleep(Duration::from_millis(700)).await;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests { #[test] fn durations() { assert_eq!(super::dur("30m"), 1800); assert_eq!(super::dur("3h"), 10800); assert_eq!(super::dur("1d"), 86400); } }
