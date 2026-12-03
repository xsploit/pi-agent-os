//! Always-on machinery inside the broker:
//!  * goal scheduler   - goals with `every_s` or `at` (HH:MM local) spawn tasks
//!  * OS watchers      - journald (warnings+), udev (USB/disks), new files in
//!                       the human's Downloads, NetworkManager, CPU temperature
//!  * triggers         - config rules turn matching events straight into tasks
//!  * inbox + triage   - everything else lands in the inbox; the cheap watcher
//!                       model triages the batch every few minutes
//!  * hooks            - scripts in /var/lib/piagent/hooks print `wake: ...`
//! Background tasks are read-only unless their goal/trigger allows actions.
use crate::broker::Broker;
use crate::store::{new_id, now};
use regex::Regex;
use rusqlite::params;
use serde_json::{json, Value};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

fn local(t: f64) -> libc::tm {
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(t as libc::time_t), &mut tm);
        tm
    }
}
pub fn local_hhmm() -> String { hhmm(now()) }
pub fn hhmm(t: f64) -> String { let tm = local(t); format!("{:02}:{:02}", tm.tm_hour, tm.tm_min) }
pub fn local_date(t: f64) -> String { let tm = local(t); format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday) }
/// The last time it was `at` (HH:MM, local) at or before `t`.
pub fn last_time(at: &str, t: f64) -> f64 {
    let at = minutes(at).unwrap_or(0.0) as i32;
    // mktime works on the local calendar, so days of 23 or 25 hours come out right (a skipped time moves forward)
    let on = |days_ago: i32| {
        let mut tm = local(t);
        (tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec, tm.tm_isdst) = (tm.tm_mday - days_ago, at / 60, at % 60, 0, -1);
        unsafe { libc::mktime(&mut tm) as f64 }
    };
    if on(0) > t { on(1) } else { on(0) }
}
pub fn minutes(x: &str) -> Option<f64> { x.split_once(':').and_then(|(h, m)| Some(h.parse::<f64>().ok()? * 60.0 + m.parse::<f64>().ok()?)) }

pub fn due(goal: &Value, t: f64, hhmm: &str) -> bool {
    let last = goal["last_run"].as_f64().unwrap_or(0.0);
    let every = goal["every_s"].as_f64().unwrap_or(0.0);
    let at = goal["at_hhmm"].as_str().unwrap_or("");
    if every > 0.0 && t - last >= every { return true; }
    // once per day at `at`, or later the same day when the Pi was off at that time
    let (Some(now_m), Some(at_m)) = (minutes(hhmm), minutes(at)) else { return false };
    let today = t - (now_m - at_m) * 60.0;
    now_m >= at_m && goal["created"].as_f64().unwrap_or(t) <= today && last < today - 60.0
}

pub async fn scheduler(b: Arc<Broker>) {
    loop {
        let hhmm = local_hhmm();
        let t = now();
        b.release_held().await;
        for g in b.store.q("SELECT * FROM goals WHERE status='active'", params![]) {
            if due(&g, t, &hhmm) {
                b.store.exec("UPDATE goals SET last_run=? WHERE id=?", params![t, g["id"].as_str().unwrap_or("")]);
                let busy = b.store.one("SELECT id FROM tasks WHERE goal_id=? AND status IN ('queued','running')", params![g["id"].as_str().unwrap_or("")]);
                if busy.is_some() { continue; }
                let prompt = format!("Scheduled run of goal {}: {}\nCheck what changed since last time. If nothing needs the human, finish quietly with 'nothing new'.",
                                     g["id"].as_str().unwrap_or(""), g["text"].as_str().unwrap_or(""));
                // routine checks use the research model, not the (often dearer) one the human talks to
                b.submit(&prompt, "goal", "researcher", true, g["allow_actions"].as_i64() == Some(1), g["id"].as_str().unwrap_or(""), "");
            }
        }
        // triage the inbox every 5 minutes if anything new arrived
        let new = b.store.q("SELECT * FROM inbox WHERE status='new' ORDER BY created LIMIT 40", params![]);
        let last_triage = b.store.one("SELECT max(created) t FROM tasks WHERE source='triage'", params![]).and_then(|r| r["t"].as_f64()).unwrap_or(0.0);
        if !new.is_empty() && t - last_triage > 300.0 {
            let items: Vec<String> = new.iter().map(|e| format!("- [{}] {}", e["kind"].as_str().unwrap_or(""), e["text"].as_str().unwrap_or(""))).collect();
            for e in &new { b.store.exec("UPDATE inbox SET status='triaged' WHERE id=?", params![e["id"].as_str().unwrap_or("")]); }
            b.submit(&format!("Triage these system events. Notify the human only about things that matter (failures, security, full disk, overheating, new device they likely care about). Otherwise finish with 'nothing important'.\n{}", items.join("\n")),
                     "triage", "watcher", true, false, "", "");
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

struct Trigger { kind: String, re: Regex, prompt: String, allow_actions: bool }

fn triggers(b: &Broker) -> Vec<Trigger> {
    b.cfg.get("triggers").and_then(|v| v.as_array()).cloned().unwrap_or_default().iter().filter_map(|t| Some(Trigger {
        kind: t["kind"].as_str()?.to_string(), re: Regex::new(t["match"].as_str().unwrap_or(".*")).ok()?,
        prompt: t["prompt"].as_str()?.to_string(), allow_actions: t["allow_actions"].as_bool().unwrap_or(false),
    })).collect()
}

/// Route one OS event: a matching trigger becomes a task, everything else goes to the inbox.
fn on_event(b: &Arc<Broker>, trig: &[Trigger], kind: &str, text: &str) {
    let text: String = text.chars().take(600).collect();
    let _ = b.events.send(json!({"event": "os", "kind": kind, "text": text}));
    for t in trig {
        if t.kind == kind && t.re.is_match(&text) {
            b.submit(&format!("{}\n\nEvent ({kind}): {text}", t.prompt), "trigger", "", true, t.allow_actions, "", "");
            return;
        }
    }
    // de-duplicate: the same event text within 30 minutes is recorded once
    if b.store.one("SELECT id FROM inbox WHERE text=? AND created>?", params![text, now() - 1800.0]).is_some() { return; }
    b.store.exec("INSERT INTO inbox VALUES(?,?,?,?,'new')", params![new_id("ev"), now(), kind, text]);
}

async fn watch_lines(b: Arc<Broker>, kind: &'static str, program: &'static str, args: Vec<String>, filter: fn(&str) -> Option<String>) {
    let trig = Arc::new(triggers(&b));
    loop {
        let child = Command::new(program).args(&args).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn();
        let Ok(mut child) = child else { eprintln!("agentd: watcher {kind}: {program} not available"); return; };
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if let Some(ev) = filter(&l) { on_event(&b, &trig, kind, &ev.replace(['\r', '\n'], " ")); }
        }
        let _ = child.wait().await;
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

fn journal_filter(l: &str) -> Option<String> {
    let v: Value = serde_json::from_str(l).ok()?;
    let unit = v["_SYSTEMD_UNIT"].as_str().or(v["SYSLOG_IDENTIFIER"].as_str()).unwrap_or("?");
    if unit.starts_with("piagent") { return None; } // never react to ourselves
    let msg = v["MESSAGE"].as_str().unwrap_or("");
    // well-known harmless noise on Raspberry Pi OS
    const NOISE: &[&str] = &["RTKit", "kauditd_printk_skb", "callbacks suppressed", "gkr-pam", "pam_unix(sudo", "Unknown key name"];
    if NOISE.iter().any(|n| msg.contains(n)) { return None; }
    Some(format!("{unit}: {msg}"))
}
fn udev_filter(l: &str) -> Option<String> {
    let l = l.trim();
    if l.starts_with("UDEV") && (l.contains(" add ") || l.contains(" remove ")) { Some(l.to_string()) } else { None }
}
fn pass(l: &str) -> Option<String> { let l = l.trim(); if l.is_empty() { None } else { Some(l.to_string()) } }

pub fn start_watchers(b: Arc<Broker>) {
    tokio::spawn(scheduler(b.clone()));
    tokio::spawn(watch_lines(b.clone(), "journal", "journalctl", vec!["-f".into(), "-n".into(), "0".into(), "-p".into(), "warning".into(), "-o".into(), "json".into()], journal_filter));
    tokio::spawn(watch_lines(b.clone(), "udev", "udevadm", vec!["monitor".into(), "--udev".into(), "--subsystem-match=usb".into(), "--subsystem-match=block".into(), "--subsystem-match=sound".into()], udev_filter));
    tokio::spawn(watch_lines(b.clone(), "net", "nmcli", vec!["monitor".into()], pass));
    if let Some((_, _, home)) = crate::config::lookup_user(&b.cfg.s("general.session_user")) {
        let dl = format!("{home}/Downloads");
        let _ = std::fs::create_dir_all(&dl);
        tokio::spawn(watch_lines(b.clone(), "file", "inotifywait", vec!["-m".into(), "-q".into(), "-e".into(), "close_write,moved_to".into(), "--format".into(), "%w%f".into(), dl], pass));
    }
    tokio::spawn(thermal(b.clone()));
    tokio::spawn(hooks(b));
}

async fn thermal(b: Arc<Broker>) {
    let trig = triggers(&b);
    let mut hot = false;
    loop {
        if let Ok(s) = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp") {
            let c = s.trim().parse::<f64>().unwrap_or(0.0) / 1000.0;
            if c >= 80.0 && !hot { hot = true; on_event(&b, &trig, "thermal", &format!("CPU temperature {c:.1}C")); }
            if c < 70.0 { hot = false; }
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/// Hooks: scripts in /etc/piagent/hooks.d (root-owned, so only the human can
/// add or enable them - the agent cannot plant persistence) run as the agent
/// user inside the tools slice on their own cadence (`# every: <seconds>`,
/// default 300). A line `wake: <text>` creates a read-only background task.
/// Only files ending in `.hook` run.
async fn hooks(b: Arc<Broker>) {
    let dir = crate::config::etc().join("hooks.d");
    let _ = std::fs::create_dir_all(&dir);
    let mut last: std::collections::HashMap<String, f64> = Default::default();
    loop {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                if !name.ends_with(".hook") || name.starts_with('.') { continue; }
                let src = std::fs::read_to_string(&p).unwrap_or_default();
                let every = src.lines().find_map(|l| l.strip_prefix("# every:").and_then(|x| x.trim().parse::<f64>().ok())).unwrap_or(300.0);
                if now() - last.get(&name).copied().unwrap_or(0.0) < every { continue; }
                last.insert(name.clone(), now());
                let path = p.to_string_lossy().to_string();
                let c = crate::tools::sys::user_cmd(&b.ctx, "agent", "bash", &[&path]);
                if let Ok((_, out)) = crate::tools::sys::run(c, Duration::from_secs(60)).await {
                    for l in out.lines() {
                        if let Some(w) = l.strip_prefix("wake:") {
                            b.submit(&format!("Hook {name} woke you: {}", w.trim()), "hook", "", true, false, "", "");
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn goal_due() {
        let g = json!({"every_s": 3600, "last_run": 1000.0, "at_hhmm": ""});
        assert!(!due(&g, 2000.0, "08:00"));
        assert!(due(&g, 4700.0, "08:00"));
        let g = json!({"every_s": 0, "last_run": 0.0, "at_hhmm": "08:00"});
        assert!(due(&g, 100000.0, "08:00"));
        assert!(!due(&g, 100000.0, "08:01"));
        let g = json!({"every_s": 0, "last_run": 99990.0, "at_hhmm": "08:00"});
        assert!(!due(&g, 100000.0, "08:00"));
    }
    #[test] fn a_daily_goal_missed_while_off_runs_later_that_day() {
        let day = 86400.0;
        let g = |last: f64, created: f64| json!({"every_s": 0, "last_run": last, "created": created, "at_hhmm": "08:00"});
        let at_ten = 10.0 * day;
        assert!(due(&g(at_ten - 26.0 * 3600.0, 1.0), at_ten, "10:00")); // last ran yesterday at 8
        assert!(!due(&g(at_ten - 7200.0, 1.0), at_ten, "10:00")); // ran today at 8
        assert!(!due(&g(0.0, at_ten - 60.0), at_ten, "10:00")); // created after 8 today: starts tomorrow
        assert!(!due(&g(at_ten - 26.0 * 3600.0, 1.0), at_ten - 3.0 * 3600.0, "07:00"));
    }
    #[test] fn last_time_is_in_the_past_day() {
        let t = now();
        for at in ["00:00", "08:00", "23:59"] {
            let x = last_time(at, t);
            assert!(x <= t && t - x <= 86400.0 && hhmm(x + 1.0) == at, "{at}");
        }
        assert_eq!(last_time(&hhmm(t), t), t.floor() - (t as i64 % 60) as f64);
    }
    #[test] fn filters() {
        assert!(journal_filter(r#"{"_SYSTEMD_UNIT":"piagent-broker.service","MESSAGE":"x"}"#).is_none());
        assert_eq!(journal_filter(r#"{"_SYSTEMD_UNIT":"ssh.service","MESSAGE":"fail"}"#).unwrap(), "ssh.service: fail");
        assert!(udev_filter("UDEV  [123.4] add      /devices/usb1 (usb)").is_some());
        assert!(udev_filter("KERNEL[1] add /x").is_none());
    }
}
