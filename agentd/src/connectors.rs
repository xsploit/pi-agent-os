//! Connectors: outside services the agent may use through a fixed list of
//! methods. A manifest (built in, or root-owned in /etc/piagent/connectors.d)
//! says what exists; the human's permission says allow / ask / deny; the token
//! stays in Sentinel and is added by the broker for that service's host only.
use crate::policy::{host_of, Risk};
use anyhow::{bail, Context};
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

const BUILTIN: &str = include_str!("connectors.toml");

/// All manifests as one JSON object keyed by connector id (read once at start).
fn catalog() -> &'static Map<String, Value> {
    static C: OnceLock<Map<String, Value>> = OnceLock::new();
    C.get_or_init(|| {
        let mut all = parse(BUILTIN).unwrap_or_default();
        for e in std::fs::read_dir(crate::config::etc().join("connectors.d")).into_iter().flatten().flatten() {
            let p = e.path();
            if p.extension().map(|x| x != "toml").unwrap_or(true) { continue; }
            match std::fs::read_to_string(&p).map_err(anyhow::Error::from).and_then(|t| parse(&t)) {
                Ok(m) => all.extend(m),
                Err(e) => eprintln!("agentd: connector {} ignored: {e:#}", p.display()),
            }
        }
        all
    })
}

fn parse(text: &str) -> anyhow::Result<Map<String, Value>> {
    let v: Value = serde_json::to_value(toml::from_str::<toml::Value>(text)?)?;
    let m = v.as_object().context("not a table")?.clone();
    for (id, c) in &m {
        for k in ["title", "base", "secret", "header"] { if !c[k].is_string() { bail!("{id}: {k} is missing"); } }
        for (name, d) in c["methods"].as_object().with_context(|| format!("{id}: no methods"))? {
            if !["allow", "ask", "deny"].contains(&d["permission"].as_str().unwrap_or("")) { bail!("{id}.{name}: permission must be allow, ask or deny"); }
            if !d["method"].is_string() || !d["path"].as_str().map(|p| p.starts_with('/')).unwrap_or(false) { bail!("{id}.{name}: method or path is missing"); }
        }
    }
    Ok(m)
}

fn find<'a>(args: &'a Value) -> anyhow::Result<(&'static Value, &'static Value, &'a str, &'a str)> {
    let (svc, name) = (args["service"].as_str().context("service")?, args["method"].as_str().context("method")?);
    let c = catalog().get(svc).with_context(|| format!("no connector '{svc}'"))?;
    let m = c["methods"].get(name).with_context(|| format!("{svc} has no method '{name}'; only documented methods exist"))?;
    Ok((c, m, svc, name))
}

/// What the human set for a method, else the manifest default. `saved` looks up a setting.
fn permission(svc: &str, name: &str, default: &str, saved: &dyn Fn(&str) -> String) -> String {
    let s = saved(&setting_key(svc, name));
    if s.is_empty() { default.to_string() } else { s }
}

fn setting_key(svc: &str, name: &str) -> String { format!("connector:{svc}.{name}") }

/// Setting key for a human override; errors when the method or value does not exist.
pub fn override_key(svc: &str, name: &str, value: &str) -> anyhow::Result<String> {
    find(&json!({"service": svc, "method": name}))?;
    if !["allow", "ask", "deny"].contains(&value) { bail!("permission must be allow, ask or deny"); }
    Ok(setting_key(svc, name))
}

/// Risk for the policy engine; Err = not allowed at all.
pub fn risk(args: &Value, saved: &dyn Fn(&str) -> String) -> anyhow::Result<Risk> {
    let (_, m, svc, name) = find(args)?;
    let reads = m["method"] == "GET" || m["reads"] == true;
    Ok(match permission(svc, name, m["permission"].as_str().unwrap_or("ask"), saved).as_str() {
        "allow" if reads => Risk::Read,
        "allow" => Risk::Act,
        "ask" => Risk::Danger,
        _ => bail!("{svc}.{name} is switched off by the human"),
    })
}

fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn plain(v: &Value) -> String { v.as_str().map(String::from).unwrap_or_else(|| v.to_string()) }

/// Turn a connector call into an http_request with a secret placeholder.
pub fn build(args: &Value) -> anyhow::Result<Value> {
    let (c, m, svc, name) = find(args)?;
    let mut params = args["params"].as_object().cloned().unwrap_or_default();
    let known: Vec<&str> = m["params"].as_str().unwrap_or("").split(',').map(str::trim).collect();
    if let Some(k) = params.keys().find(|k| !known.contains(&k.as_str())) { bail!("{svc}.{name} has no parameter '{k}' (only: {})", known.join(", ")); }
    let mut path = m["path"].as_str().unwrap_or("").to_string();
    while let Some(a) = path.find('{') {
        let b = a + path[a..].find('}').context("bad path in manifest")?;
        let key = path[a + 1..b].to_string();
        let v = plain(&params.remove(&key).with_context(|| format!("parameter '{key}' is required"))?);
        // an empty, "." or ".." segment would reach a different endpoint
        if matches!(v.as_str(), "" | "." | "..") { bail!("bad value for '{key}'"); }
        path.replace_range(a..=b, &encode(&v));
    }
    let method = m["method"].as_str().unwrap_or("GET");
    let mut url = format!("{}{path}", c["base"].as_str().unwrap_or(""));
    let mut headers = c["extra_headers"].as_object().cloned().unwrap_or_default();
    headers.insert(c["header"].as_str().unwrap_or("").into(), json!(format!("{}{{{{secret:{}}}}}", c["prefix"].as_str().unwrap_or(""), c["secret"].as_str().unwrap_or(""))));
    let mut out = json!({"method": method});
    if method == "GET" {
        let q: Vec<String> = params.iter().map(|(k, v)| format!("{}={}", encode(k), encode(&plain(v)))).collect();
        if !q.is_empty() { url = format!("{url}?{}", q.join("&")); }
    } else {
        headers.insert("Content-Type".into(), json!("application/json; charset=utf-8"));
        out["body"] = json!(Value::Object(params).to_string());
    }
    out["url"] = json!(url);
    out["headers"] = Value::Object(headers);
    Ok(out)
}

/// For Settings and for the agent: methods, permissions, whether a token is saved.
pub fn list(saved: &dyn Fn(&str) -> String, has_secret: &dyn Fn(&str) -> bool) -> Value {
    json!(catalog().iter().map(|(id, c)| json!({
        "id": id, "title": c["title"], "help": c["help"], "secret": c["secret"], "hosts": [host_of(c["base"].as_str().unwrap_or(""))],
        "connected": has_secret(c["secret"].as_str().unwrap_or("")),
        "methods": c["methods"].as_object().into_iter().flatten().map(|(n, m)| json!({"name": n, "params": m["params"],
            "writes": m["method"] != "GET" && m["reads"] != true,
            "permission": permission(id, n, m["permission"].as_str().unwrap_or("ask"), saved)})).collect::<Vec<_>>(),
    })).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn none(_: &str) -> String { String::new() }

    #[test] fn builtin_manifests_are_valid() { assert!(parse(BUILTIN).unwrap().len() >= 4); }

    #[test] fn bad_manifests_are_refused() {
        assert!(parse("[x]\ntitle='X'\nbase='https://x'\nsecret='S'\nheader='A'\n[x.methods]\nm={method='GET',path='/a',permission='maybe'}").is_err());
    }

    #[test] fn permissions_map_to_risk() {
        let send = json!({"service": "slack", "method": "send_message"});
        assert_eq!(risk(&send, &none).unwrap(), Risk::Danger);
        assert_eq!(risk(&json!({"service": "slack", "method": "read_channel"}), &none).unwrap(), Risk::Read);
        assert_eq!(risk(&send, &|k| if k == "connector:slack.send_message" { "allow".into() } else { String::new() }).unwrap(), Risk::Act);
        assert!(risk(&send, &|_| "deny".into()).is_err());
        assert!(risk(&json!({"service": "slack", "method": "admin_delete"}), &none).is_err());
    }

    #[test] fn params_cannot_escape_the_documented_endpoint() {
        let call = |p: Value| build(&json!({"service": "github", "method": "read_issue", "params": p}));
        let ok = call(json!({"owner": "a/../../x", "repo": "r", "number": 5})).unwrap();
        assert_eq!(ok["url"], "https://api.github.com/repos/a%2F..%2F..%2Fx/r/issues/5");
        assert_eq!(ok["headers"]["Authorization"], "Bearer {{secret:GITHUB_TOKEN}}");
        assert!(call(json!({"owner": "..", "repo": "r", "number": 5})).is_err());
        assert!(call(json!({"owner": "a", "repo": "r"})).is_err());
        assert!(call(json!({"owner": "a", "repo": "r", "number": 5, "admin": true})).is_err());
    }

    #[test] fn writes_send_json() {
        let r = build(&json!({"service": "slack", "method": "send_message", "params": {"channel": "C1", "text": "hi"}})).unwrap();
        assert_eq!(r["url"], "https://slack.com/api/chat.postMessage");
        assert_eq!(serde_json::from_str::<Value>(r["body"].as_str().unwrap()).unwrap(), json!({"channel": "C1", "text": "hi"}));
    }
}
