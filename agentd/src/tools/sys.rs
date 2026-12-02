//! Shell, files, system administration, Pi hardware.
use super::{private_path, Ctx, ToolOut};
use crate::config::lookup_user;
use anyhow::{bail, Context};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const MAX_OUT: usize = 30_000;

pub fn is_root() -> bool { unsafe { libc::geteuid() == 0 } }

pub fn clip(s: &str) -> String {
    if s.len() <= MAX_OUT { return s.to_string(); }
    let head: String = s.chars().take(MAX_OUT / 2).collect();
    let tail: String = s.chars().rev().take(MAX_OUT / 2).collect::<Vec<_>>().into_iter().rev().collect();
    format!("{head}\n…[{} bytes cut]…\n{tail}", s.len() - MAX_OUT)
}

/// Resolve 'agent' | 'user' | 'root' to a login name.
pub fn who_name(ctx: &Ctx, who: &str) -> String {
    match who {
        "user" => ctx.cfg.s("general.session_user"),
        "root" => "root".into(),
        _ => ctx.cfg.s("general.agent_user"),
    }
}

/// Environment of a user's graphical session (Wayland first, X11 fallback).
pub fn session_env(uid: u32, home: &str, name: &str) -> Vec<(String, String)> {
    let rt = format!("/run/user/{uid}");
    let mut env = vec![
        ("HOME".into(), home.to_string()), ("USER".into(), name.to_string()), ("LOGNAME".into(), name.to_string()),
        ("PATH".into(), "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into()),
        ("XDG_RUNTIME_DIR".into(), rt.clone()), ("DBUS_SESSION_BUS_ADDRESS".into(), format!("unix:path={rt}/bus")),
        ("LANG".into(), "C.UTF-8".into()),
    ];
    if let Ok(rd) = std::fs::read_dir(&rt) {
        let mut socks: Vec<String> = rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("wayland-") && !n.ends_with(".lock")).collect();
        socks.sort();
        if let Some(s) = socks.first() { env.push(("WAYLAND_DISPLAY".into(), s.clone())); }
    }
    env.push(("DISPLAY".into(), ":0".into()));
    env
}

/// A command that runs as `who` with that user's session environment. When
/// the broker is not root (development), it runs as the current user.
pub fn user_cmd(ctx: &Ctx, who: &str, program: &str, args: &[&str]) -> Command {
    let name = who_name(ctx, who);
    if !is_root() || name == "root" {
        let mut c = Command::new(program);
        c.args(args);
        if is_root() {
            if let Some((uid, _, home)) = lookup_user(&ctx.cfg.s("general.session_user")) {
                // root still needs a display to reach for desktop tools
                for (k, v) in session_env(uid, &home, "root") { if k.contains("WAYLAND") || k == "XDG_RUNTIME_DIR" || k == "DISPLAY" { c.env(k, v); } }
            }
        }
        return c;
    }
    let (uid, gid, home) = lookup_user(&name).unwrap_or((65534, 65534, "/nonexistent".into()));
    let mut c = Command::new("setpriv");
    c.arg(format!("--reuid={uid}")).arg(format!("--regid={gid}")).arg("--init-groups").arg("--").arg(program).args(args);
    c.env_clear();
    for (k, v) in session_env(uid, &home, &name) { c.env(k, v); }
    c.current_dir(&home);
    c
}

/// Run to completion with a timeout; returns (exit code, combined output).
pub async fn run(mut c: Command, timeout: Duration) -> anyhow::Result<(i32, String)> {
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let child = c.spawn().context("spawn")?;
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(o)) => {
            let mut s = String::from_utf8_lossy(&o.stdout).to_string();
            let e = String::from_utf8_lossy(&o.stderr);
            if !e.trim().is_empty() { if !s.is_empty() { s.push('\n'); } s.push_str(&e); }
            Ok((o.status.code().unwrap_or(-1), clip(&s)))
        }
        Ok(Err(e)) => Err(e.into()),
        Err(_) => bail!("timed out after {}s", timeout.as_secs()),
    }
}
pub async fn run_simple(program: &str, args: &[&str]) -> String {
    let mut c = Command::new(program);
    c.args(args);
    match run(c, Duration::from_secs(20)).await { Ok((_, s)) => s.trim().to_string(), Err(e) => format!("({program}: {e})") }
}

// ------------------------------------------------------------- shell + jobs
#[derive(Default)]
pub struct JobState { pub out: String, pub code: Option<i32>, pub pid: u32, pub command: String }
#[derive(Default, Clone)]
pub struct Jobs(pub Arc<Mutex<HashMap<String, Arc<Mutex<JobState>>>>>);

pub async fn shell(ctx: &Ctx, a: &Value) -> anyhow::Result<ToolOut> {
    let cmd = a["command"].as_str().context("command required")?;
    let who = a["run_as"].as_str().unwrap_or("agent");
    let mut c = user_cmd(ctx, who, "bash", &["-lc", cmd]);
    if let Some(d) = a["cwd"].as_str() { c.current_dir(d); }
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().context("spawn bash")?;
    let st = Arc::new(Mutex::new(JobState { pid: child.id().unwrap_or(0), command: cmd.into(), ..Default::default() }));
    for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
                 child.stderr.take().map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>)].into_iter().flatten() {
        let st = st.clone();
        tokio::spawn(async move {
            let mut pipe = pipe; let mut buf = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut buf).await {
                if n == 0 { break; }
                let mut s = st.lock().unwrap();
                s.out.push_str(&String::from_utf8_lossy(&buf[..n]));
                if s.out.len() > 4 * MAX_OUT { let cut = s.out.len() - 2 * MAX_OUT; s.out.drain(..cut); }
            }
        });
    }
    let hard = Duration::from_secs(a["timeout_s"].as_u64().unwrap_or(1800));
    let st2 = st.clone();
    let waiter = tokio::spawn(async move {
        let code = match tokio::time::timeout(hard, child.wait()).await {
            Ok(Ok(s)) => s.code().unwrap_or(-1),
            _ => { let _ = child.kill().await; -9 }
        };
        tokio::time::sleep(Duration::from_millis(50)).await; // let readers drain
        st2.lock().unwrap().code = Some(code);
    });
    let yield_s = a["yield_s"].as_u64().unwrap_or(10);
    let _ = tokio::time::timeout(Duration::from_secs(yield_s), async {
        loop { if st.lock().unwrap().code.is_some() { break; } tokio::time::sleep(Duration::from_millis(40)).await; }
    }).await;
    let s = st.lock().unwrap();
    if let Some(code) = s.code {
        return Ok(ToolOut::text(format!("exit {code}\n{}", clip(&s.out))));
    }
    drop(s);
    let id = crate::store::new_id("job");
    ctx.jobs.0.lock().unwrap().insert(id.clone(), st.clone());
    std::mem::drop(waiter);
    let out = st.lock().unwrap().out.clone();
    Ok(ToolOut::text(format!("still running after {yield_s}s; job id {id}. Output so far:\n{}", clip(&out))))
}

pub async fn job(ctx: &Ctx, a: &Value) -> anyhow::Result<ToolOut> {
    let id = a["id"].as_str().context("id")?;
    let st = ctx.jobs.0.lock().unwrap().get(id).cloned().context("no such job")?;
    if a["kill"].as_bool().unwrap_or(false) {
        let pid = st.lock().unwrap().pid as i32;
        if pid > 0 { unsafe { libc::kill(-pid, libc::SIGTERM); libc::kill(pid, libc::SIGTERM); } }
    }
    let s = st.lock().unwrap();
    Ok(ToolOut::json(json!({"id": id, "command": s.command, "running": s.code.is_none(), "exit": s.code, "output": clip(&s.out)})))
}

// ------------------------------------------------------------- files
pub async fn read_file(a: &Value) -> anyhow::Result<ToolOut> {
    let p = a["path"].as_str().context("path")?;
    let data = tokio::fs::read(p).await.with_context(|| format!("read {p}"))?;
    let text = String::from_utf8_lossy(&data);
    let off = a["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let lim = a["limit"].as_u64().unwrap_or(2000) as usize;
    let body: Vec<String> = text.lines().skip(off - 1).take(lim).enumerate().map(|(i, l)| format!("{:>5}\t{l}", i + off)).collect();
    let mut o = ToolOut::text(clip(&body.join("\n")));
    o.external = true;
    Ok(o)
}

pub async fn write_file(_ctx: &Ctx, a: &Value) -> anyhow::Result<ToolOut> {
    let p = a["path"].as_str().context("path")?;
    let content = a["content"].as_str().unwrap_or("");
    if let Some(dir) = std::path::Path::new(p).parent() { tokio::fs::create_dir_all(dir).await.ok(); }
    if a["append"].as_bool().unwrap_or(false) {
        use tokio::io::AsyncWriteExt;
        let mut f = tokio::fs::OpenOptions::new().create(true).append(true).open(p).await?;
        f.write_all(content.as_bytes()).await?;
    } else {
        tokio::fs::write(p, content).await.with_context(|| format!("write {p}"))?;
    }
    Ok(ToolOut::text(format!("wrote {} bytes to {p}", content.len())))
}

pub async fn list_dir(a: &Value) -> anyhow::Result<ToolOut> {
    let p = a["path"].as_str().context("path")?;
    let mut rd = tokio::fs::read_dir(p).await.with_context(|| format!("list {p}"))?;
    let mut rows = vec![];
    while let Some(e) = rd.next_entry().await? {
        let md = e.metadata().await.ok();
        let kind = md.as_ref().map(|m| if m.is_dir() { "dir" } else { "file" }).unwrap_or("?");
        rows.push(format!("{kind}\t{}\t{}", md.map(|m| m.len()).unwrap_or(0), e.file_name().to_string_lossy()));
    }
    rows.sort();
    Ok(ToolOut::text(clip(&rows.join("\n"))))
}

pub async fn find_files(a: &Value) -> anyhow::Result<ToolOut> {
    let root = a["root"].as_str().context("root")?;
    let mut args = vec![root.to_string(), "-xdev".into(), "-type".into(), "f".into()];
    if let Some(n) = a["name"].as_str() { args.push("-iname".into()); args.push(n.into()); }
    let mut c = Command::new("find");
    c.args(&args);
    let (_, mut out) = run(c, Duration::from_secs(60)).await?;
    if let Some(t) = a["contains"].as_str() {
        let files: Vec<&str> = out.lines().take(5000).collect();
        let mut g = Command::new("grep");
        g.arg("-l").arg("-I").arg("-F").arg(t).args(&files);
        out = run(g, Duration::from_secs(60)).await.map(|r| r.1).unwrap_or_default();
    }
    let lines: Vec<&str> = out.lines().take(500).collect();
    Ok(ToolOut::text(format!("{} matches\n{}", lines.len(), lines.join("\n"))))
}

pub async fn system_info(_ctx: &Ctx) -> anyhow::Result<ToolOut> {
    let model = std::fs::read_to_string("/proc/device-tree/model").unwrap_or_default().trim_matches('\0').to_string();
    let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default().lines()
        .find(|l| l.starts_with("PRETTY_NAME=")).unwrap_or("").replace("PRETTY_NAME=", "").replace('"', "");
    Ok(ToolOut::json(json!({
        "model": model, "os": os, "kernel": run_simple("uname", &["-r"]).await,
        "uptime": run_simple("uptime", &["-p"]).await,
        "temp": run_simple("vcgencmd", &["measure_temp"]).await,
        "throttled": run_simple("vcgencmd", &["get_throttled"]).await,
        "memory": run_simple("free", &["-h"]).await, "disk": run_simple("df", &["-h", "/", "/boot/firmware"]).await,
        "ips": run_simple("hostname", &["-I"]).await, "sessions": run_simple("loginctl", &["list-sessions", "--no-legend"]).await,
    })))
}

pub async fn http_request(ctx: &Ctx, a: &Value) -> anyhow::Result<ToolOut> {
    let url = a["url"].as_str().context("url")?;
    let method = reqwest::Method::from_bytes(a["method"].as_str().unwrap_or("GET").to_uppercase().as_bytes())?;
    let mut rq = ctx.http.request(method, url).timeout(Duration::from_secs(60));
    if let Some(h) = a["headers"].as_object() { for (k, v) in h { rq = rq.header(k, v.as_str().unwrap_or("")); } }
    if let Some(b) = a["body"].as_str() { rq = rq.body(b.to_string()); }
    let r = rq.send().await?;
    let status = r.status();
    let ct = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let body = r.text().await.unwrap_or_default();
    Ok(ToolOut::ext(format!("HTTP {status} ({ct})\n{}", clip(&body))))
}

// ------------------------------------------------------------- admin
pub async fn processes(a: &Value) -> anyhow::Result<ToolOut> {
    let out = run_simple("ps", &["-eo", "pid,user,%cpu,%mem,etime,comm,args", "--sort=-%cpu"]).await;
    let f = a["filter"].as_str().unwrap_or("").to_lowercase();
    let rows: Vec<&str> = out.lines().enumerate().filter(|(i, l)| *i == 0 || f.is_empty() || l.to_lowercase().contains(&f))
        .map(|(_, l)| l).take(60).collect();
    Ok(ToolOut::text(rows.join("\n")))
}
pub async fn kill_process(a: &Value) -> anyhow::Result<ToolOut> {
    let pid = a["pid"].as_i64().context("pid")?;
    let sig = format!("-{}", a["signal"].as_str().unwrap_or("TERM"));
    Ok(ToolOut::text(run_simple("kill", &[&sig, &pid.to_string()]).await))
}
pub async fn service(ctx: &Ctx, a: &Value) -> anyhow::Result<ToolOut> {
    let name = a["name"].as_str().context("name")?;
    let act = a["action"].as_str().unwrap_or("status");
    let user = a["user"].as_bool().unwrap_or(false);
    let c = if act == "logs" {
        let mut v = vec!["-n", "120", "--no-pager"];
        if user { v.push("--user"); }
        v.extend(["-u", name]);
        if user { user_cmd(ctx, "user", "journalctl", &v) } else { let mut c = Command::new("journalctl"); c.args(&v); c }
    } else {
        let mut v = vec![act, name, "--no-pager"];
        if user { v.insert(0, "--user"); }
        if user { user_cmd(ctx, "user", "systemctl", &v) } else { let mut c = Command::new("systemctl"); c.args(&v); c }
    };
    let (code, out) = run(c, Duration::from_secs(60)).await?;
    Ok(ToolOut::text(format!("exit {code}\n{out}")))
}
pub async fn packages(a: &Value) -> anyhow::Result<ToolOut> {
    let names: Vec<String> = a["names"].as_array().map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    if names.iter().any(|n| n.starts_with('-')) { bail!("package names may not start with '-'"); }
    let mut c = Command::new("apt-get");
    c.env("DEBIAN_FRONTEND", "noninteractive");
    match a["action"].as_str().unwrap_or("") {
        "search" => { c = Command::new("apt-cache"); c.arg("search").args(&names); }
        "show" => { c = Command::new("apt-cache"); c.arg("show").args(&names); }
        "list_installed" => { c = Command::new("dpkg-query"); c.args(["-W", "-f", "${Package} ${Version}\n"]).args(&names); }
        "install" => { c.args(["install", "-y"]).args(&names); }
        "remove" => { c.args(["remove", "-y"]).args(&names); }
        "upgrade" => { c = Command::new("bash"); c.args(["-c", "apt-get update && DEBIAN_FRONTEND=noninteractive apt-get -y upgrade"]); }
        x => bail!("bad action {x}"),
    }
    let (code, out) = run(c, Duration::from_secs(1800)).await?;
    Ok(ToolOut::text(format!("exit {code}\n{out}")))
}
pub async fn network(a: &Value) -> anyhow::Result<ToolOut> {
    let ssid = a["ssid"].as_str().unwrap_or("");
    let pw = a["password"].as_str().unwrap_or("");
    let args: Vec<&str> = match a["action"].as_str().unwrap_or("status") {
        "status" => vec!["-t", "device", "status"],
        "wifi_list" => vec!["-t", "-f", "SSID,SIGNAL,SECURITY", "device", "wifi", "list", "--rescan", "auto"],
        "wifi_connect" if pw.is_empty() => vec!["device", "wifi", "connect", ssid],
        "wifi_connect" => vec!["device", "wifi", "connect", ssid, "password", pw],
        "wifi_off" => vec!["radio", "wifi", "off"],
        "wifi_on" => vec!["radio", "wifi", "on"],
        x => bail!("bad action {x}"),
    };
    let mut c = Command::new("nmcli");
    c.args(&args);
    let (code, out) = run(c, Duration::from_secs(60)).await?;
    Ok(ToolOut::text(format!("exit {code}\n{out}")))
}
pub async fn audio(ctx: &Ctx, a: &Value) -> anyhow::Result<ToolOut> {
    let v = format!("{}%", a["value"].as_u64().unwrap_or(50).min(150));
    let (prog, args): (&str, Vec<&str>) = match a["action"].as_str().unwrap_or("status") {
        "status" => ("wpctl", vec!["status"]),
        "volume" => ("wpctl", vec!["set-volume", "@DEFAULT_AUDIO_SINK@", &v]),
        "mute" => ("wpctl", vec!["set-mute", "@DEFAULT_AUDIO_SINK@", "1"]),
        "unmute" => ("wpctl", vec!["set-mute", "@DEFAULT_AUDIO_SINK@", "0"]),
        "play" => ("pw-play", vec![a["file"].as_str().unwrap_or("")]),
        x => bail!("bad action {x}"),
    };
    let (code, out) = run(user_cmd(ctx, "user", prog, &args), Duration::from_secs(120)).await?;
    Ok(ToolOut::text(format!("exit {code}\n{out}")))
}
pub async fn power(a: &Value) -> anyhow::Result<ToolOut> {
    let act = match a["action"].as_str().unwrap_or("") { "reboot" => "reboot", "shutdown" => "poweroff", "suspend" => "suspend", x => bail!("bad action {x}") };
    Ok(ToolOut::text(run_simple("systemctl", &[act]).await))
}
pub async fn pi_hardware(ctx: &Ctx, a: &Value) -> anyhow::Result<ToolOut> {
    let pin = a["pin"].as_u64().unwrap_or(0).to_string();
    Ok(ToolOut::text(match a["action"].as_str().unwrap_or("temp") {
        "temp" => run_simple("vcgencmd", &["measure_temp"]).await,
        "throttled" => run_simple("vcgencmd", &["get_throttled"]).await,
        "gpio_get" => run_simple("pinctrl", &["get", &pin]).await,
        "gpio_set" => {
            let lvl = if a["value"].as_u64().unwrap_or(0) == 1 { "dh" } else { "dl" };
            run_simple("pinctrl", &["set", &pin, "op", lvl]).await
        }
        "camera_photo" => {
            let path = format!("/var/lib/piagent/media/photo-{}.jpg", crate::store::now() as u64);
            let _ = std::fs::create_dir_all("/var/lib/piagent/media");
            let mut c = Command::new("rpicam-still");
            c.args(["-n", "-t", "800", "-o", &path]);
            let (code, out) = run(c, Duration::from_secs(30)).await?;
            let _ = ctx;
            format!("exit {code} saved {path}\n{out}")
        }
        x => bail!("bad action {x}"),
    }))
}

pub fn taints(name: &str, a: &Value) -> bool {
    match name {
        "read_file" => a["path"].as_str().map(private_path).unwrap_or(false),
        "shell" => a["command"].as_str().map(|c| c.contains("/home/") || c.contains("~/") || c.contains("$HOME")).unwrap_or(false),
        _ => super::spec(name).map(|s| s.taints).unwrap_or(false),
    }
}
