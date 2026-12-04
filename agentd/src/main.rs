//! agentd - Tuse. One binary, chosen by subcommand or by the name it
//! is started as:
//!   agentd broker   root daemon (policy, tools, keys, D-Bus, socket, web UI)
//!   agentd brain    the agent team (runs as user `agent`)
//!   agent ...       command-line client (symlink to agentd)
mod accounts;
mod brain;
mod budget;
mod broker;
mod codex_voice;
mod combos;
mod composio;
mod config;
mod connectors;
mod ctl;
mod dbus;
mod decider;
mod devices;
mod email_api;
mod events;
mod hooks;
mod http;
mod life;
mod llm;
mod mail;
mod policy;
mod providers;
mod push;
mod relay;
mod remote_mcp;
mod skills;
mod store;
mod tools;
mod voice;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().collect();
    let argv0 = std::path::Path::new(&args[0]).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    if argv0 == "agent" { return ctl::main(args.split_off(1)).await; }
    match args.get(1).map(|s| s.as_str()) {
        Some("broker") => {
            let cfg = config::Config::load()?;
            let b = broker::Broker::new(cfg)?;
            events::start_watchers(b.clone());
            tokio::spawn(life::scheduler(b.clone()));
            let db = b.clone();
            tokio::spawn(async move { if let Err(e) = dbus::serve(db).await { eprintln!("agentd: D-Bus disabled: {e:#}"); } });
            let hb = b.clone();
            tokio::spawn(async move { if let Err(e) = http::serve(hb).await { eprintln!("agentd: web UI failed: {e:#}"); } });
            eprintln!("agentd {VERSION}: broker on {}", config::socket_path().display());
            tokio::select! {
                r = broker::serve_socket(b) => r,
                _ = tokio::signal::ctrl_c() => Ok(()),
            }
        }
        Some("brain") => brain::run().await,
        Some("ctl") => ctl::main(args.split_off(2)).await,
        Some("config") => { println!("{}", config::DEFAULTS); Ok(()) }
        Some("version") | Some("--version") => { println!("agentd {VERSION}"); Ok(()) }
        _ => { eprintln!("usage: agentd broker | brain | ctl <args> | config | version"); std::process::exit(2) }
    }
}
