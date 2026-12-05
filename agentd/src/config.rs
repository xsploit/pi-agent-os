//! /etc/piagent/agent.toml merged over built-in defaults; keys from keys.env.
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

pub fn etc() -> PathBuf { PathBuf::from(std::env::var("PIAGENT_ETC").unwrap_or("/etc/piagent".into())) }
pub fn state() -> PathBuf { PathBuf::from(std::env::var("PIAGENT_STATE").unwrap_or("/var/lib/piagent".into())) }
pub fn run_dir() -> PathBuf { PathBuf::from(std::env::var("PIAGENT_RUN").unwrap_or("/run/piagent".into())) }
pub fn socket_path() -> PathBuf { run_dir().join("broker.sock") }

pub const DEFAULTS: &str = r#"
[general]
# full     = everything runs except "danger" actions, which ask first
# ask      = every action that changes something asks first
# readonly = only reading tools run
autonomy = "full"
session_user = "pi"          # the human's desktop user
agent_user = "agent"         # the agent's own Linux user + its own desktop
approval_timeout_s = 300
web_bind = "127.0.0.1:47800"
max_steps = 60
# http_request reaches only the public internet; list private addresses the agent may
# reach anyway, as "host:port" (e.g. "homeassistant.local:8123")
local_hosts = []

# Model endpoints. Keys live in /etc/piagent/keys.env (root-only) and are
# attached by the broker. The brain never sees them.
[providers.vercel]
kind = "openai"
base_url = "https://ai-gateway.vercel.sh/v1"
key_env = "AI_GATEWAY_API_KEY"

[providers.anthropic]
kind = "anthropic"
base_url = "https://api.anthropic.com"
key_env = "ANTHROPIC_API_KEY"

[providers.openai]
kind = "openai"
base_url = "https://api.openai.com/v1"
key_env = "OPENAI_API_KEY"

# Meta's model API (Muse models), OpenAI-compatible.
[providers.meta]
kind = "openai"
base_url = "https://api.meta.ai/v1"
key_env = "MODEL_API_KEY"

# The human's own ChatGPT plan, after they sign in under Settings.
[providers.chatgpt]
kind = "chatgpt"
base_url = "https://api.openai.com/v1"
key_env = ""

[providers.local]
kind = "openai"
base_url = "http://127.0.0.1:11434/v1"
key_env = ""

# The team. Escalation walks `tiers` upward when review fails.
[roles.watcher]
provider = "local"
model = "qwen3:4b"
fallback = "operator"
about = "cheap always-on triage of OS events; offline fallback"

[roles.operator]
provider = "vercel"
model = "deepseek/deepseek-v4.1-flash-1017"
about = "lead agent and default doer: desktop, browser, files, system"

[roles.researcher]
provider = "vercel"
model = "deepseek/deepseek-v4.1-flash-1017"
about = "web research and reading"

[roles.reviewer]
provider = "vercel"
model = "deepseek/deepseek-v4.1-flash-1017"
about = "checks other agents' work against the goal"

[roles.coder]
provider = "vercel"
model = "deepseek/deepseek-v4.1-flash-1017"
about = "everyday coding"

[roles.hard]
provider = "vercel"
model = "deepseek/deepseek-v4.1-flash-1017"
about = "hard coding and hard problems"

[roles.hardest]
provider = "vercel"
model = "deepseek/deepseek-v4.1-flash-1017"
about = "the hardest problems only"

[team]
tiers = ["operator", "hard", "hardest"]
review = true
review_rounds = 2

[sentinel]
egress_allow = []
block_money_movement = true

# Event triggers: kind = journal|udev|file|net|thermal|goal ; match = regex on
# the event text ; prompt = what the agent should do (event text appended).
# [[triggers]]
# kind = "file"
# match = "Downloads/.*\\.pdf$"
# prompt = "Summarize this new PDF and file it under ~/Documents/Inbox."
"#;

#[derive(Clone)]
pub struct Config { pub v: Value }

impl Config {
    pub fn load() -> anyhow::Result<Self> {
        let mut base: toml::Value = toml::from_str(DEFAULTS)?;
        let p = etc().join("agent.toml");
        if let Ok(s) = std::fs::read_to_string(&p) {
            let over: toml::Value = toml::from_str(&s)?;
            merge(&mut base, over);
        }
        Ok(Config { v: serde_json::to_value(base)? })
    }
    pub fn from_str(extra: &str) -> anyhow::Result<Self> {
        let mut base: toml::Value = toml::from_str(DEFAULTS)?;
        merge(&mut base, toml::from_str(extra)?);
        Ok(Config { v: serde_json::to_value(base)? })
    }
    pub fn s(&self, path: &str) -> String {
        self.get(path).and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
    }
    pub fn get(&self, path: &str) -> Option<&Value> {
        let mut cur = &self.v;
        for part in path.split('.') { cur = cur.get(part)?; }
        Some(cur)
    }
    pub fn u(&self, path: &str, d: u64) -> u64 { self.get(path).and_then(|v| v.as_u64()).unwrap_or(d) }
    pub fn b(&self, path: &str) -> bool { self.get(path).and_then(|v| v.as_bool()).unwrap_or(false) }
}

fn merge(base: &mut toml::Value, over: toml::Value) {
    match (base, over) {
        (toml::Value::Table(b), toml::Value::Table(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(bv) if bv.is_table() && v.is_table() => merge(bv, v),
                    _ => { b.insert(k, v); }
                }
            }
        }
        (b, o) => *b = o,
    }
}

/// KEY=VALUE lines from keys.env; the file wins, the environment only fills keys it lacks.
pub fn load_keys() -> HashMap<String, String> {
    let mut keys = HashMap::new();
    if let Ok(s) = std::fs::read_to_string(etc().join("keys.env")) {
        for line in s.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim().trim_matches('"').trim_matches('\'');
                if !v.is_empty() { keys.insert(k.trim().to_string(), v.to_string()); }
            }
        }
    }
    // the file the human edits in Settings always wins; the environment only fills a key the file does not have
    for k in ["AI_GATEWAY_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY", "VERCEL_TOKEN"] {
        if let Ok(v) = std::env::var(k) { if !v.is_empty() { keys.entry(k.into()).or_insert(v); } }
    }
    keys
}

/// uid/gid/home for a user name, from /etc/passwd.
pub fn lookup_user(name: &str) -> Option<(u32, u32, String)> {
    let s = std::fs::read_to_string("/etc/passwd").ok()?;
    for line in s.lines() {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() >= 6 && f[0] == name {
            return Some((f[2].parse().ok()?, f[3].parse().ok()?, f[5].to_string()));
        }
    }
    None
}
