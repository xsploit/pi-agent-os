# Pi Agent OS: guide for a reviewer

A Raspberry Pi OS image (Debian 13, Pi 5) with an always-on agent built in. Running on a real Pi since 2026-12-02.
One Rust binary, `agentd`, in two roles, plus a web page served by it.

| Part | Runs as | Job |
|---|---|---|
| `agentd broker` (`agentd/src/broker.rs`) | root | policy, approvals, keys, accounts, tasks, tools, web page |
| `agentd brain` (`brain.rs`) | `agent` | the model loop; no keys, talks to the broker over a socket |
| browser (`tools/browser.rs`) | `agentweb` | its own Chromium and screen; control port is root only |
| apps (`tools/apps.rs`) | `agentapp` | bots and relays with secrets the agent cannot read |

## Rules the design depends on
1. The `agent` user may be hijacked. Nothing it says authorizes anything (`policy.rs`).
2. An approval covers one exact payload, by hash.
3. The shell has no network unless a command asks. After a task touched private data, that request goes to the human.
4. Programs on the Pi never count as the human, also not through the human's tailnet (`http.rs`, `os/stage-agent/files/tailnet.nft`). This was a real hole, found and closed on 2026-12-03.
5. Secrets are placeholders for the model and filled in by the broker for named tools and websites.
6. Updates are signed, checked for health and rolled back (`os/stage-agent/files/update.sh`).

## Please look hard at
- Ways for the `agent` user to act as the human: sockets, D-Bus, tailnet, web token, the desktop.
- Data leaving through files: tracking is per task, so a later task can send what an earlier one saved. A network broker is planned and not built.
- `apps.rs`: the copy between users, the unit file, secrets in logs.
- `same_site` and `from_this_device` in `http.rs`.
- Crash recovery: every action a task takes leaves a receipt (written before, finished after). A restarted task is told what it already did; asking for a finished action again returns the old result, an action still running after a brain restart is waited for, and one cut off by a full crash is refused once with "check whether it happened" before it may run again. Receipts are matched on tool + arguments with placeholders, so secrets never land in them.

## Known gaps
No network broker, no prompt-injection detector, no payments, no agent mailbox, no phone app (web page over Tailscale).
Email code exists but was never used with a real account. Codex live voice was proven on a PC, not signed in on the Pi.

## Tests
`build/wsl-agentd.sh` runs unit tests and the end-to-end suite; `tests/ui/verify.py` drives the page against a fake server.
The wording of the prompts and skills (`brain.rs`, `agentd/skills/`) is our own.
