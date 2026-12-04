//! Programs that keep running (bots, relays, watchers) with secrets the agent never sees.
//! They run as the separate user `agentapp` from a copy of the code made when the human approved
//! the start, so neither the agent's later edits nor a look at its own processes reveals a token.
use super::{sys, Ctx, ToolOut};
use anyhow::{bail, Context};
use serde_json::{json, Value};
use std::{io::Write, os::unix::fs::{OpenOptionsExt, PermissionsExt}, path::PathBuf, process::Stdio, time::Duration};
use tokio::process::Command;

const T: Duration = Duration::from_secs(60);
fn conf() -> PathBuf { crate::config::etc().join("apps") }
fn unit(name: &str) -> String { format!("piagent-app-{name}.service") }

pub fn name_ok(n: &str) -> bool { !n.is_empty() && n.len() <= 32 && !n.starts_with('-') && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') }

/// KEY="value" lines for systemd: only plain names, no line breaks.
fn env_file(env: &Value) -> anyhow::Result<String> {
    let mut out = String::new();
    for (k, v) in env.as_object().into_iter().flatten() {
        let v = v.as_str().context("environment values must be text")?;
        let reserved = ["PATH", "HOME", "USER", "SHELL"].contains(&k.as_str()) || k.starts_with("LD_");
        if k.is_empty() || k.len() > 64 || reserved || k.starts_with(|c: char| c.is_ascii_digit()) || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') { bail!("bad environment name {k}"); }
        if v.len() > 16_000 || v.chars().any(|c| c.is_control()) { bail!("bad value for {k}"); }
        out.push_str(&format!("{k}=\"{}\"\n", v.replace('\\', "\\\\").replace('"', "\\\"")));
    }
    Ok(out)
}

fn unit_text(name: &str) -> String {
    let (conf, code) = (conf(), format!("/var/lib/piagent-apps/{name}"));
    format!("[Unit]\nDescription=Tuse app {name}\nAfter=network-online.target piagent-tailnet.service\nRequires=piagent-tailnet.service\nStartLimitIntervalSec=600\nStartLimitBurst=10\n\n\
        [Service]\nUser=agentapp\nGroup=agentapp\nWorkingDirectory={code}/code\nEnvironment=HOME={code}/data DATA_DIR={code}/data PYTHONUNBUFFERED=1\nEnvironmentFile={c}/{name}.env\nExecStart=/bin/bash {c}/{name}.sh\n\
        Restart=always\nRestartSec=10\nMemoryMax=768M\nTasksMax=256\nCPUQuota=150%\nNoNewPrivileges=yes\nCapabilityBoundingSet=\nProtectSystem=strict\nProtectHome=yes\nPrivateTmp=yes\nPrivateDevices=yes\nProtectKernelTunables=yes\nProtectControlGroups=yes\nRestrictSUIDSGID=yes\nReadWritePaths={code}/data\nInaccessiblePaths=-/run/piagent -/run/dbus\n\n[Install]\nWantedBy=multi-user.target\n", c = conf.display())
}

fn write(path: &std::path::Path, text: &str, mode: u32) -> anyhow::Result<()> {
    let tmp = path.with_extension("new");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
    f.write_all(text.as_bytes())?;
    // the broker runs with umask 077, which would hide the start script from the app
    f.set_permissions(std::fs::Permissions::from_mode(mode))?;
    f.sync_all()?;
    Ok(std::fs::rename(&tmp, path)?)
}

async fn sh(program: &str, args: &[&str]) -> anyhow::Result<String> {
    let mut c = Command::new(program);
    c.args(args);
    let (code, out) = sys::run(c, T).await?;
    if code != 0 { bail!("{program} failed: {}", out.chars().take(600).collect::<String>()); }
    Ok(out)
}

/// Copies waiting for the human's answer live here: root-only, so neither the agent nor a running app can change them.
pub const STAGE: &str = "/var/lib/piagent-apps/.staged";
fn dir_ok(dir: &str) -> bool { dir.starts_with("/home/agent/") && !dir.split('/').any(|p| p == "..") }

/// Before the human is asked to start an app: a copy of its code the agent can no longer change,
/// and that copy's fingerprint for the approval card. The app then starts from exactly this copy.
pub async fn stage(ctx: &Ctx, a: &Value) -> anyhow::Result<(String, String)> {
    let dir = a["dir"].as_str().unwrap_or("");
    if !dir_ok(dir) { bail!("dir must be a folder inside /home/agent"); }
    sh("install", &["-d", "-o", "root", "-g", "root", "-m0755", "/var/lib/piagent-apps"]).await?;
    sh("install", &["-d", "-o", "root", "-g", "root", "-m0700", STAGE]).await?;
    // copies nobody approved within an hour are dropped
    let _ = sh("find", &[STAGE, "-mindepth", "1", "-maxdepth", "1", "-mmin", "+60", "-exec", "rm", "-rf", "--one-file-system", "{}", "+"]).await;
    let dest = format!("{STAGE}/{}", crate::store::new_id("code"));
    sh("install", &["-d", "-o", "agentapp", "-g", "agentapp", "-m0700", &dest]).await?;
    copy_code(ctx, dir, &dest).await?;
    let digest = sh("bash", &["-o", "pipefail", "-c", "tar -C \"$1\" --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -cf - . | sha256sum | cut -c1-16", "_", &dest]).await?;
    Ok((dest, digest.trim().to_string()))
}

/// Copy the agent's folder: read by the agent user, written by agentapp, never touched by root.
async fn copy_code(ctx: &Ctx, dir: &str, dest: &str) -> anyhow::Result<()> {
    let mut read = sys::user_cmd(ctx, "agent", "tar", &["-C", dir, "--exclude=./.git", "-cf", "-", "."]);
    let mut from = read.stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn()?;
    let out: Stdio = from.stdout.take().context("tar")?.try_into()?;
    let mut put = Command::new("setpriv");
    // at most 600 MB
    put.args(["--reuid=agentapp", "--regid=agentapp", "--clear-groups", "--", "bash", "-o", "pipefail", "-c", "head -c 600000000 | tar -C \"$1\" --no-same-owner -xf -", "_", dest]);
    put.stdin(out).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    let r = tokio::time::timeout(Duration::from_secs(300), put.output()).await.context("copying the code took too long")??;
    if !from.wait().await?.success() || !r.status.success() { bail!("could not copy {dir} (is it there, under 600 MB?): {}", String::from_utf8_lossy(&r.stderr).chars().take(300).collect::<String>()); }
    Ok(())
}

pub async fn app(ctx: &Ctx, a: &Value) -> anyhow::Result<ToolOut> {
    let (action, name) = (a["action"].as_str().unwrap_or(""), a["name"].as_str().unwrap_or(""));
    if action == "list" {
        let (_, out) = sys::run({ let mut c = Command::new("systemctl"); c.args(["list-units", "--all", "--no-legend", "--plain", "piagent-app-*"]); c }, T).await?;
        return Ok(ToolOut::text(if out.trim().is_empty() { "no apps".into() } else { out }));
    }
    if !name_ok(name) { bail!("name must be lowercase letters, digits and dashes"); }
    let (u, base) = (unit(name), format!("/var/lib/piagent-apps/{name}"));
    let file = |end: &str| conf().join(format!("{name}.{end}"));
    let unit_path = format!("/etc/systemd/system/{u}");
    match action {
        "start" => {
            if !dir_ok(a["dir"].as_str().unwrap_or("")) { bail!("dir must be a folder inside /home/agent"); }
            // only the copy the human approved (made by the broker before asking), never the live folder
            let staged = a["_code"].as_str().unwrap_or("");
            if !staged.starts_with(&format!("{STAGE}/code_")) || staged.contains("..") || !std::path::Path::new(staged).is_dir() { bail!("the code was not staged for approval; nothing was started"); }
            let cmd = a["command"].as_str().unwrap_or("").trim();
            if cmd.is_empty() || cmd.len() > 2000 || cmd.contains('\n') { bail!("command must be one line"); }
            let env = env_file(&a["env"])?;
            std::fs::create_dir_all(conf())?;
            std::fs::set_permissions(conf(), std::fs::Permissions::from_mode(0o711))?;
            let _ = sys::run({ let mut c = Command::new("systemctl"); c.args(["stop", &u]); c }, T).await;
            sh("install", &["-d", "-o", "root", "-g", "root", "-m0755", "/var/lib/piagent-apps", &base]).await?;
            sh("rm", &["-rf", "--one-file-system", "--", &format!("{base}/code")]).await?;
            sh("install", &["-d", "-o", "agentapp", "-g", "agentapp", "-m0700", &format!("{base}/data")]).await?;
            sh("mv", &["-T", staged, &format!("{base}/code")]).await?;
            write(&file("env"), &env, 0o600)?;
            write(&file("sh"), &format!("exec bash -c '{}'\n", cmd.replace('\'', "'\\''")), 0o644)?;
            write(std::path::Path::new(&unit_path), &unit_text(name), 0o644)?;
            sh("systemctl", &["daemon-reload"]).await?;
            sh("systemctl", &["enable", "--quiet", &u]).await?;
            sh("systemctl", &["reset-failed", &u]).await.ok();
            sh("systemctl", &["restart", &u]).await?;
            tokio::time::sleep(Duration::from_secs(6)).await;
            status(&u).await
        }
        "status" | "logs" => status(&u).await,
        "restart" | "stop" => {
            if !std::path::Path::new(&unit_path).exists() { bail!("no such app"); }
            if action == "stop" { sh("systemctl", &["disable", "--now", "--quiet", &u]).await?; } else { sh("systemctl", &["restart", &u]).await?; }
            status(&u).await
        }
        "remove" => {
            let _ = sys::run({ let mut c = Command::new("systemctl"); c.args(["disable", "--now", "--quiet", &u]); c }, T).await;
            for p in [PathBuf::from(&unit_path), file("env"), file("sh")] { let _ = std::fs::remove_file(p); }
            sh("rm", &["-rf", "--one-file-system", "--", &base]).await?;
            sh("systemctl", &["daemon-reload"]).await?;
            Ok(ToolOut::text(format!("removed {name}, its code copy, its data and its saved environment")))
        }
        _ => bail!("action must be start, stop, restart, status, logs, list or remove"),
    }
}

async fn status(u: &str) -> anyhow::Result<ToolOut> {
    let show = sys::run({ let mut c = Command::new("systemctl"); c.args(["show", u, "-p", "ActiveState,SubState,NRestarts,ExecMainStatus,ActiveEnterTimestamp,MemoryCurrent"]); c }, T).await?.1;
    let log = sys::run({ let mut c = Command::new("journalctl"); c.args(["-u", u, "-n", "40", "--no-pager", "-o", "cat"]); c }, T).await?.1;
    // what a running program prints can come from strangers
    Ok(ToolOut::ext(format!("{show}\nLast log lines:\n{log}")))
}

/// What the approval card says about a start.
pub fn risk_is_read(a: &Value) -> bool { ["status", "logs", "list"].contains(&a["action"].as_str().unwrap_or("")) }

pub fn schema() -> Value {
    json!({"type": "object", "properties": {
        "action": {"type": "string", "enum": ["start", "stop", "restart", "status", "logs", "list", "remove"]},
        "name": {"type": "string", "description": "short lowercase name, e.g. discord-bot"},
        "dir": {"type": "string", "description": "start: folder under /home/agent with the code and its dependencies (a venv made with --copies is not portable: use pip install --target ./lib, or npm install in the folder)"},
        "command": {"type": "string", "description": "start: one line, run inside the copied folder, e.g. PYTHONPATH=lib python3 bot.py"},
        "env": {"type": "object", "description": "start: environment, e.g. {\"DISCORD_TOKEN\": \"{{secret:DISCORD_TOKEN}}\"}. Give every value again on each start."}}, "required": ["action"]})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn file_modes_do_not_depend_on_the_umask() {
        let p = std::env::temp_dir().join(crate::store::new_id("mode"));
        for mode in [0o644, 0o600] {
            write(&p, "x", mode).unwrap();
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, mode);
        }
    }
    #[test] fn names_and_environment_are_strict() {
        assert!(name_ok("discord-bot") && !name_ok("../x") && !name_ok("A") && !name_ok("") && !name_ok("-x") && !name_ok("a b"));
        assert_eq!(env_file(&json!({"TOKEN": "a\"b\\c $X"})).unwrap(), "TOKEN=\"a\\\"b\\\\c $X\"\n");
        for bad in [json!({"LD_PRELOAD": "x"}), json!({"A B": "x"}), json!({"A": "x\nB=1"}), json!({"1A": "x"}), json!({"PATH": "x"}), json!({"A": 1})] { assert!(env_file(&bad).is_err(), "{bad}"); }
        let u = unit_text("bot");
        assert!(u.contains("User=agentapp") && u.contains("ProtectHome=yes") && u.contains("Requires=piagent-tailnet.service") && !u.contains("  ["));
    }
}

#[cfg(test)]
mod staging_tests {
    use super::*;
    #[tokio::test] async fn an_app_starts_only_from_the_copy_the_human_approved() {
        let b = crate::broker::test_broker();
        let a = json!({"action": "start", "name": "demo", "dir": "/home/agent/demo", "command": "python3 app.py"});
        let e = app(&b.ctx, &a).await.err().expect("refused").to_string();
        assert!(e.contains("not staged"), "{e}");
        let mut forged = a.clone();
        forged["_code"] = json!("/home/agent/demo");
        assert!(app(&b.ctx, &forged).await.err().expect("refused").to_string().contains("not staged"));
    }
}
