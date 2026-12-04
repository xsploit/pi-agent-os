//! Hooks: small scripts in /etc/piagent/hooks.d (root-owned, so the agent cannot plant one)
//! that run as the agent user on their own cadence (`# every: <seconds>`, default 300) and
//! wake the agent with a line `wake: <text>`. A hook is OFF until the human has seen a test run
//! of exactly this version and switched it on; any change to the file switches it off again.
use crate::broker::Broker;
use crate::store::now;
use anyhow::{bail, Context};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const MAX_SCRIPT: usize = 16_000;
const MAX_OUTPUT: usize = 4_000;

fn hash(t: &str) -> String { format!("{:x}", Sha256::digest(t.replace('\r', ""))) }
fn s<'a>(v: &'a Value, k: &str) -> &'a str { v[k].as_str().unwrap_or("") }

/// Letters, digits, - and _; the file is `<name>.hook`.
fn valid_name(n: &str) -> bool { !n.is_empty() && n.len() <= 40 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') }
pub fn every(src: &str) -> f64 {
    src.lines().find_map(|l| l.strip_prefix("# every:").and_then(|x| x.trim().parse::<f64>().ok())).unwrap_or(300.0).clamp(30.0, 7.0 * 86400.0)
}
/// The `wake:` lines of a run; anything else is just output.
pub fn wakes(out: &str) -> Vec<String> {
    out.lines().filter_map(|l| l.strip_prefix("wake:")).map(|w| w.trim().chars().take(500).collect::<String>()).filter(|w| !w.is_empty()).take(5).collect()
}
fn scripts(d: &Path) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = std::fs::read_dir(d).into_iter().flatten().flatten().filter_map(|e| {
        let name = e.file_name().to_string_lossy().strip_suffix(".hook")?.to_string();
        if !valid_name(&name) { return None; }
        Some((name, std::fs::read_to_string(e.path()).ok()?))
    }).collect();
    v.sort();
    v
}

impl Broker {
    fn hook_state(&self) -> Map<String, Value> { serde_json::from_str(&self.setting("hooks")).unwrap_or_default() }
    fn save_hook_state(&self, m: &Map<String, Value>) { self.set_setting("hooks", &Value::Object(m.clone()).to_string()) }

    /// What the human sees: every hook, whether it is on, and its last test.
    pub fn hook_list(&self) -> Value {
        let st = self.hook_state();
        json!(scripts(&self.hooks_dir).into_iter().map(|(name, src)| {
            let h = hash(&src);
            let x = st.get(&name).cloned().unwrap_or(json!({}));
            json!({"name": name, "script": src, "every_s": every(&src), "on": x["on"] == json!(h),
                   "changed": !s(&x, "on").is_empty() && x["on"] != json!(h), "tested": x["tested"] == json!(h), "test": x["test"], "last_run": x["last_run"]})
        }).collect::<Vec<_>>())
    }

    /// Write a hook. It starts (or goes back to) off.
    pub fn hook_save(&self, name: &str, script: &str) -> anyhow::Result<Value> {
        if !valid_name(name) { bail!("name: letters, digits, - and _ only, at most 40"); }
        if script.trim().is_empty() || script.len() > MAX_SCRIPT { bail!("the script must be between 1 and {MAX_SCRIPT} characters"); }
        let d = self.hooks_dir.clone();
        std::fs::create_dir_all(&d)?;
        let path = d.join(format!("{name}.hook"));
        std::fs::write(&path, script.replace('\r', ""))?;
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?; }
        Ok(json!({"ok": true, "on": false}))
    }

    pub fn hook_remove(&self, name: &str) -> anyhow::Result<Value> {
        if !valid_name(name) { bail!("no such hook"); }
        let _ = std::fs::remove_file(self.hooks_dir.join(format!("{name}.hook")));
        let mut st = self.hook_state();
        st.remove(name);
        self.save_hook_state(&st);
        Ok(json!({"ok": true}))
    }

    /// One run now, exactly as it would run when on, but nothing wakes: the human sees what would.
    pub async fn hook_test(&self, name: &str) -> anyhow::Result<Value> {
        let src = scripts(&self.hooks_dir).into_iter().find(|x| x.0 == name).context("no such hook")?.1;
        let (code, out) = self.hook_run(name).await?;
        Ok(self.record_test(name, &hash(&src), code, &out))
    }
    fn record_test(&self, name: &str, h: &str, code: i32, out: &str) -> Value {
        let test = json!({"ts": now(), "exit": code, "output": out.chars().take(MAX_OUTPUT).collect::<String>(), "wakes": wakes(out)});
        let mut st = self.hook_state();
        let x = st.entry(name.to_string()).or_insert(json!({}));
        x["test"] = test.clone();
        // a failed run does not count as checked
        x["tested"] = if code == 0 { json!(h) } else { Value::Null };
        self.save_hook_state(&st);
        test
    }

    /// On only after a successful test of this exact version.
    pub fn hook_switch(&self, name: &str, on: bool) -> anyhow::Result<Value> {
        let src = scripts(&self.hooks_dir).into_iter().find(|x| x.0 == name).context("no such hook")?.1;
        let h = hash(&src);
        let mut st = self.hook_state();
        let x = st.entry(name.to_string()).or_insert(json!({}));
        if on && x["tested"] != json!(h) { bail!("test this version first: a hook only goes on after you have seen a successful test run"); }
        x["on"] = if on { json!(h) } else { Value::Null };
        self.save_hook_state(&st);
        Ok(json!({"ok": true, "on": on}))
    }

    async fn hook_run(&self, name: &str) -> anyhow::Result<(i32, String)> {
        let path = self.hooks_dir.join(format!("{name}.hook")).to_string_lossy().to_string();
        crate::tools::sys::run(crate::tools::sys::user_cmd(&self.ctx, "agent", "bash", &[&path]), Duration::from_secs(60)).await
    }

    /// Hooks the human switched on, each on its own cadence.
    pub async fn run_hooks(self: Arc<Self>) {
        let _ = std::fs::create_dir_all(&self.hooks_dir);
        loop {
            let st = self.hook_state();
            for (name, src) in scripts(&self.hooks_dir) {
                let x = st.get(&name).cloned().unwrap_or(json!({}));
                if x["on"] != json!(hash(&src)) { continue; } // off, or changed since it was switched on
                if now() - x["last_run"].as_f64().unwrap_or(0.0) < every(&src) { continue; }
                let mut fresh = self.hook_state();
                if let Some(y) = fresh.get_mut(&name) { y["last_run"] = json!(now()); }
                self.save_hook_state(&fresh);
                if let Ok((_, out)) = self.hook_run(&name).await {
                    for w in wakes(&out) { self.submit(&format!("Hook {name} woke you: {w}"), "hook", "", true, false, "", ""); }
                }
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{test_broker, Caller};

    #[test] fn parsing() {
        assert_eq!(every("#!/bin/bash\n# every: 60\necho"), 60.0);
        assert_eq!(every("echo"), 300.0);
        assert_eq!(every("# every: 1"), 30.0, "not more often than every 30 s");
        assert_eq!(wakes("checking\nwake: door opened\nwake:   \nwake: second"), ["door opened", "second"]);
        for bad in ["", "../x", "a b", "a.hook", &"x".repeat(41)] { assert!(!valid_name(bad), "{bad}"); }
    }

    #[tokio::test] async fn a_hook_is_off_until_a_test_of_this_version_passed() {
        let b = test_broker();
        let pi = Caller::Human("pi".into());
        b.handle(&pi, "hook.save", json!({"name": "door", "script": "# every: 60\necho wake: door"})).await.unwrap();
        let row = |b: &Broker| b.hook_list()[0].clone();
        assert_eq!((row(&b)["on"].clone(), row(&b)["every_s"].clone()), (json!(false), json!(60.0)));
        assert!(b.handle(&pi, "hook.switch", json!({"name": "door", "on": true})).await.unwrap_err().to_string().contains("test this version first"));
        let h = hash(&row(&b)["script"].as_str().unwrap().to_string());
        // a failing run does not count
        b.record_test("door", &h, 1, "oops");
        assert!(b.hook_switch("door", true).is_err());
        let t = b.record_test("door", &h, 0, "wake: door\nfine");
        assert_eq!(t["wakes"], json!(["door"]));
        b.handle(&pi, "hook.switch", json!({"name": "door", "on": true})).await.unwrap();
        assert_eq!(row(&b)["on"], true);
        // any change switches it off and needs a new test
        b.hook_save("door", "# every: 60\necho wake: window").unwrap();
        assert_eq!((row(&b)["on"].clone(), row(&b)["changed"].clone(), row(&b)["tested"].clone()), (json!(false), json!(true), json!(false)));
        assert!(b.hook_switch("door", true).is_err());
        // only the human manages hooks
        for m in ["hook.list", "hook.save", "hook.test", "hook.switch", "hook.remove"] {
            assert!(b.handle(&Caller::Brain, m, json!({"name": "door", "script": "x", "on": true})).await.is_err(), "{m}");
        }
        b.handle(&pi, "hook.remove", json!({"name": "door"})).await.unwrap();
        assert_eq!(b.hook_list(), json!([]));
        assert!(b.hook_save("../evil", "x").is_err());
    }
}
