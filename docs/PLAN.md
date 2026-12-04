# Tuse — how the AI is embedded in the OS

Goal: a Raspberry Pi OS image where an always-on agent team is part of the operating system itself — a boot-time system service with its own user, desktop and browser, reachable from every app, able to do anything the machine can do, and governed by a policy layer it cannot rewrite.

It is **not** an app or an MCP server bolted on top. MCP exists only as one optional adapter so outside agents (Claude Code, Codex) can borrow the same governed tools.

## 1. Architecture

```
                 human: hotkey chat window · `agent` CLI · phone via Tailscale · D-Bus apps · desktop prompts
                                                   │
 ┌──────────────────────────── agentd broker (root, systemd, starts at boot) ─────────────────────────────┐
 │  front ends: unix socket (kernel uid = identity) · D-Bus org.piagent.Agent1 · web UI/SSE · /mcp       │
 │  POLICY: allow/ask/block · hard blocks · payload-frozen approvals · saved rules · taint · modes       │
 │  SENTINEL: secrets as {{secret:NAME}} placeholders, injected per tool/host, scrubbed from output       │
 │  MODEL PROXY: holds all API keys (Vercel AI Gateway / Anthropic / OpenAI / local Ollama)               │
 │  TOOLS: shell(as agent|root|user) · files · systemd · apt · nmcli · PipeWire · GPIO/camera · windows   │
 │         · apps · AT-SPI accessibility · clipboard · notifications · own Chromium via CDP · [pixels]    │
 │  ALWAYS-ON: goal scheduler · journald/udev/inotify/NetworkManager/thermal watchers · hooks · inbox    │
 │  STATE: SQLite (tasks, goals, approvals, rules, memory claims, audit) · crash-safe re-queue           │
 └───────────────▲──────────────────────────────────────────────────────────────────────────────────────┘
                 │ only path to the system (socket, uid-checked)
 ┌───────────────┴──────────── agentd brain (user `agent`, no privileges, no keys, systemd-hardened) ─────┐
 │  lead (GPT-6.2 Sol) ─┬─ browser agent (only one that drives the browser; assignment in, report out)    │
 │                      ├─ spawn_agent → researcher / reviewer / coder (GPT-6.2 Astra), parallel           │
 │                      ├─ escalate → hard (Claude Opus 5.5) → hardest (Claude Fable 5.2)                  │
 │                      └─ run_coding_engine → Codex CLI / Claude Code (their tools also via /mcp)        │
 │  reviewer gate: Astra checks evidence vs goal; 2 failures → next tier                                   │
 └────────────────────────────────────────────────────────────────────────────────────────────────────────┘
   agent's own computer: headless labwc session (user agent) + Chromium(CDP :9222) → wayvnc :5901 → noVNC :6080
```

## 2. Layers of embedding (what makes it "deep")

| Layer | How the agent is part of it |
|---|---|
| Image / boot | `stage-agent` in pi-gen bakes the agent into the OS image; services start at boot before login (`multi-user.target`), linger for the agent user, first-boot setup |
| Identity | its own Linux user `agent` with its own home, desktop session and browser profile; kernel-verified identity (SO_PEERCRED, D-Bus uid) separates agent from human |
| Privilege | root broker as the single privileged executor (like NetworkManager/polkit are for their domains); the agent process itself is unprivileged and systemd-sandboxed |
| IPC | D-Bus system service `org.piagent.Agent1` (any app/panel/script can submit tasks and receive events), unix socket, CLI on every shell |
| Desktop | labwc keybind Super+Space opens the chat window; desktop notifications for results; approval prompts with buttons on the desktop; file-manager "Ask the agent" action; menu launcher |
| Window system | wlroots protocols: list/focus/close windows (foreign-toplevel), keyboard (virtual-keyboard), pointer (virtual-pointer), screenshots (screencopy) |
| App internals | AT-SPI accessibility tree: read and press controls inside GTK/Qt/Chromium apps without pixels |
| Web | its own Chromium driven over DevTools by a dedicated browser agent; human can watch/take over over VNC |
| System services | systemd units + journal, apt, NetworkManager, PipeWire, logind sessions |
| Hardware | GPIO (`pinctrl`), camera (`rpicam-still`), temperature/throttling (`vcgencmd`), USB/disk events (udev) |
| Kernel events | journald stream, udev monitor, inotify, thermal zone |

## 3. Access the agent needs, and how each is granted

| Capability | Mechanism | Default risk |
|---|---|---|
| Run commands | broker spawns `bash` via `setpriv` as `agent` (default), the human, or root | act; dangerous patterns → ask; disk wipes, self-policy edits → hard block |
| Files | broker reads/writes any path | read / act; private paths taint the task |
| Install software | `apt-get` through the broker | search=read, install=act, remove=danger |
| Services | `systemctl` / `journalctl` | status/logs=read, stop/disable=danger |
| Network | `nmcli`; HTTP requests with Sentinel secrets | GET=read; sending data after reading private data = ask |
| Desktop windows/apps | `lswt`, `wlrctl`, `gtk-launch` in the target session | act |
| Inside apps | AT-SPI via `/usr/lib/piagent/a11y.py` in the session | read / act |
| Browser | own Chromium (CDP), browser agent only, no page JS for the model | navigation=read, click/type=act, checkout/payment words=danger, card numbers=block |
| Keyboard/mouse/screenshots | `wtype`, `wlrctl pointer`, `grim` — **off by default** (`team.computer_use=true` enables) | act |
| Audio, power, GPIO, camera | `wpctl`, `systemctl reboot`, `pinctrl`, `rpicam-still` | power=danger |
| Models | broker proxy with keys from `/etc/piagent/keys.env` (root 0600) | — |
| Coding engines | Codex CLI / Claude Code as user `agent`, MCP back into the broker | act |

Autonomy modes (`general.autonomy`): **full** (default: only danger asks), **ask** (every change asks), **readonly**. Background tasks (goals, triggers, hooks) are read-only unless a human enabled actions for that goal.

## 4. Safety model (copied from Muse/Duet/Dots/Anthropic, enforced mechanically)
1. Two domains: the brain can only *propose*; the broker decides. The agent cannot read keys, the web token, or the database, cannot approve its own requests, cannot edit rules, and cannot touch `/etc/piagent` or `/var/lib/piagent` (hard block).
2. Payload-frozen approvals: the approval binds a hash of the exact arguments; choices once / this task / always (saved rule); denial notes go back to the model; a reviewer model writes a pre-check note on the card; prompts appear outside the chat (web banner + desktop notification with buttons + CLI).
3. Secrets by placeholder; values injected only for listed tools/hosts; scrubbed from all output.
4. Taint-lite: after reading private data, sending data to a new host asks.
5. External content fencing on every web/file/program output.
6. Audit log of every call (who, what, decision, outcome).
7. Crash safety: running tasks are re-queued on restart; the agent is told to verify state before repeating irreversible actions.

## 5. The team and model routing

| Role | Default model (Vercel AI Gateway) | Used for |
|---|---|---|
| watcher | local Ollama `qwen3:4b` (falls back to operator) | triaging OS event batches cheaply, offline |
| operator (lead) | `openai/gpt-6.2-sol` | default doer and coordinator |
| researcher | `openai/gpt-6.2-astra` | web research and reading |
| reviewer | `openai/gpt-6.2-astra` | evidence-based review of results, pre-checks on approvals |
| coder | `openai/gpt-6.2-astra` (+ Codex CLI) | everyday coding |
| hard | `anthropic/claude-opus-5.5` (+ Claude Code) | hard coding / hard problems |
| hardest | `anthropic/claude-fable-5.2` | only the hardest problems |

All roles are one line each in `/etc/piagent/agent.toml`; any role can point at `anthropic` (direct API, adaptive thinking, server-side refusal fallback), `openai`, or `local`. One agent loop for every model (our own, in Rust) — no Codex app-server, no SDK runtime on the Pi.

## 6. Always-on
- **Goals**: `agent goal add "check my email for anything urgent" --every 3h` (read-only) or `--allow-actions`. Each run is a fresh task linked to the goal.
- **Triggers**: config rules map OS events to tasks (e.g. new PDF in Downloads → summarize and file it).
- **Inbox + triage**: unmatched events (journal warnings, USB, network, overheating) batch into the inbox; the watcher triages every 5 minutes and notifies only when it matters.
- **Hooks**: scripts in `/etc/piagent/hooks.d` print `wake: ...` to start a task. Each is off until the human has seen a successful test run of that exact version (Settings > Hooks); any change switches it off again.

## 7. Talking to it
Super+Space chat window (local web UI) · `agent "..."` in any terminal · D-Bus from any program · desktop notifications/approval buttons · phone or laptop through Tailscale (`tailscale serve --bg unix:/run/piagent/web-ts.sock`, logins listed in `general.tailscale_users`) · watch/take over its screen in the UI (noVNC).

## 8. Roadmap
| Phase | Status |
|---|---|
| Rust core: broker, policy, Sentinel, tools, model proxy, team, always-on, D-Bus, web, MCP, CLI | done, unit-tested (130 tests) |
| Web UI: chat with side chats and search, quick replies, approvals, goals and tracking, feed, ideas, library, documents, agent screen | done |
| Background jobs: inbox watch, feed writer, ideas, dreaming (nightly memory reflection), briefings, quiet hours | done |
| Accounts: one-tap Gmail, Outlook, Google Calendar (through Composio), any remote MCP server, ChatGPT plan sign-in, IMAP | done |
| Voice: live calls (Fish Audio agent, or Codex live voice) with mute and end call; voice messages | done |
| pi-gen image, end-to-end tests with a scripted model (16/16), VM boot test | done |
| Real Raspberry Pi 5 | running since 2026-12-02, signed over-the-air updates with health check and rollback |
| First-run setup (name, personality, model sign-in, first connections) | next |
| Hooks: off by default, test run before switching on, off again after any change | done |
| More connectors (Drive, GitHub, Slack, music) and a hosted page for API-key services | planned |
| The agent's own mail address; exporting a chat with its files | planned |
| Local wake word and offline speech | later |
| eBPF/fanotify taint tracking, Landlock for the brain | later |
| Session recording of the agent desktop (opt-in), A/B image updates | later |
