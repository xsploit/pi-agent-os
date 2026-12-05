# Tuse — interface contract

Every component must follow this file exactly. If you need to change it, say so in your report instead of improvising.

## Binary

One Rust binary, `/usr/bin/agentd` (aarch64, built from `agentd/`). `/usr/bin/agent` is a symlink to it (the CLI, chosen by argv0).

| Command | Runs as | Purpose |
|---|---|---|
| `agentd broker` | root | policy, tools, keys, task queue, D-Bus, socket, web UI |
| `agentd brain` | user `agent` | the model-driven agent team (no privileges, no keys) |
| `agent ...` / `agentd ctl ...` | any user in `agentsock` | CLI (`agent "do X"`, `agent status`, `agent approvals`, `agent approve <id> [once\|task\|always]`, `agent deny <id> [note]`, `agent goal add "..." --every 3h`) |
| `agentd config` | any | prints the default config (TOML) |

## Users and groups

| Name | Kind | Members / purpose |
|---|---|---|
| `pi` (FIRST_USER_NAME) | human | the desktop user |
| `agent` | system user, home `/home/agent`, shell `/bin/bash` | the agent's own account and desktop. Groups: `agentsock`, `video`, `render`, `audio`, `gpio`, `i2c`, `spi` (NOT `input`: that would let it read the human's keystrokes from /dev/input; it types through Wayland protocols instead) |
| `agentsock` | group | may connect to the broker socket: `agent`, `pi` |
| `agentctl` | group | humans allowed to approve actions / use the web UI token: `pi` only. **`agent` must never be in `agentctl`.** |

## Paths

| Path | Owner / mode | Content |
|---|---|---|
| `/etc/piagent/agent.toml` | root:root 0644 | config overrides (see `agentd config`) |
| `/etc/piagent/keys.env` | root:root 0600 | `AI_GATEWAY_API_KEY=`, `ANTHROPIC_API_KEY=`, `OPENAI_API_KEY=` |
| `/etc/piagent/accounts.json` | root 0600 | connected accounts with tokens (written by the broker only); `host-id` beside it is this device's stable ID for ChatGPT sign-in |
| `/etc/piagent/secrets.toml` | root:root 0600 | Sentinel secrets: `[NAME] value="..." tools=["http_request"] hosts=["github.com"]` |
| `/var/lib/piagent/` | root:root 0755 | state dir |
| `/var/lib/piagent/state.db` | root 0600 | SQLite state |
| `/var/lib/piagent/web.token` | root:agentctl 0640 | web UI token (broker creates it) |
| `/var/lib/piagent/mcp.token` | root:agentctl 0640 | shared MCP token for the human's own programs; the agent cannot read it (a coding engine gets a token bound to the task that started it, `engine.token`) |
| `/etc/piagent/hooks.d/` | root:root 0755 | hook scripts `*.hook` (`# every: 60`, print `wake: text`); off until the human tests and switches on that exact version (`hook.list/save/test/switch/remove`, human only, state in setting `hooks`); root-owned so the agent cannot plant persistence; they run as `agent` |
| `/run/piagent/broker.sock` | root:agentsock 0660 | broker JSON-RPC socket (line-delimited JSON `{"id","method","params"}` → `{"id","result"\|"error"}`) |
| `/run/piagent/web-ts.sock` | root:root 0600 | HTTP for `tailscale serve` only (Tailscale identity headers trusted here) |
| `/usr/lib/piagent/a11y.py` | root 0755 | AT-SPI helper (see below) |
| `/home/agent/work` | agent | default working folder for coding engines |

## Security rules every component relies on
- Tool processes run in `piagent-tools.slice` (via `systemd-run --scope`); the brain runs in `piagent-brain.service`. The broker treats any peer in those cgroups as the agent, whatever its uid. A human = root or a member of `agentctl`, outside those cgroups.
- File tools run with the permissions of `run_as` (default `agent`); `run_as` root/user and any action on the human's screen always need approval.
- Protected paths (`/etc/piagent`, `/var/lib/piagent`, `/run/piagent`, `/etc/shadow`, `/etc/sudoers*`, the agent's own units/binary) are blocked for every tool, even with approval.
- Only humans can list/decide approvals or edit rules.

## Network ports (all bound to 127.0.0.1)

| Port | Service |
|---|---|
| 47800 | broker web UI + `/api/rpc` + `/api/events` (SSE) + `/mcp` |
| 9222 | the agent's Chromium DevTools (CDP) |
| 5901 | wayvnc of the agent's own desktop |
| 5902 | wayvnc of the isolated browser (user `agentweb`); like 9222, root only by `browser.nft` |
| 6080 | noVNC (websockify → 5901), local use only. The web UI does not embed it: the broker serves noVNC from `/usr/share/novnc` at `/screen/` and bridges `/screen/ws` (token required) to 5901 |

## systemd units

| Unit | Notes |
|---|---|
| `piagent-broker.service` | `ExecStart=/usr/bin/agentd broker`, root, `Restart=always`, `RuntimeDirectory=piagent`, `StateDirectory=piagent`, After=network-online.target dbus.service |
| `piagent-brain.service` | `ExecStart=/usr/bin/agentd brain`, `User=agent`, `Restart=always`, After/Requires piagent-broker; hardening: `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ReadWritePaths=/home/agent`, `PrivateTmp=yes`, `ProtectKernelTunables=yes`, `ProtectKernelModules=yes`, `RestrictSUIDSGID=yes`, `SystemCallFilter=@system-service`, `CapabilityBoundingSet=` (empty) |
| `piagent-desktop.service` | the agent's own headless desktop: `User=agent`, `PAMName=login` or `XDG_RUNTIME_DIR=/run/user/<agent uid>` via `systemd-logind` linger (`loginctl enable-linger agent`), runs `labwc` with `WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_HEADLESS_OUTPUTS=1`, plus `wayvnc 127.0.0.1 5901` and `websockify --web /usr/share/novnc 127.0.0.1:6080 127.0.0.1:5901` |
| `piagent-firstboot.service` | oneshot, `ConditionPathExists=!/var/lib/piagent/.firstboot-done`: installs Claude Code + Codex CLIs for user `agent` when online, registers the MCP server for both, optionally installs Ollama (`/etc/piagent/firstboot.conf: OLLAMA=1`) |

## D-Bus

System bus name `org.piagent.Agent1`, object `/org/piagent/Agent1`, interface `org.piagent.Agent1`.
Methods (all return a JSON string): `Submit(s prompt)`, `Status()`, `GetTask(s id)`, `ListApprovals()`, `Decide(s id, s choice, s requirement, s feedback)`.
Signal: `Event(s json)` — every broker event.
Policy file `/usr/share/dbus-1/system.d/org.piagent.Agent1.conf`: root may own and call; group `agentsock` may call (the broker refuses `Decide` for the agent's uid itself).

## Web API (`http://127.0.0.1:47800`)

Auth: `Authorization: Bearer <web.token>` (SSE also accepts `?token=`). The UI gets the token from the URL fragment `#token=...` (the summon launcher reads `/var/lib/piagent/web.token`).

`POST /api/rpc` body `{"method": "...", "params": {...}}` → `{"result": ...}` or `{"error": "..."}`. Methods for humans:

- `status`, `task.submit {prompt}` → task, `task.list {limit}` → rows `{id, created, updated, source, role, status, chat_id, parent, handoff, prompt, result}`, `task.get {id}` → `{task, log:[{ts,kind,data(JSON string)}]}`, `task.cancel {id}` → `{ok, cancelled: [ids]}` (also cancels its unfinished background agents; a finished task keeps its result)
- `approval.list` → rows `{id, created, task_id, tool, args(JSON string), reason, review, status, requirement}`; `approval.decide {id, choice: allow_once|allow_task|allow_always|deny, requirement, feedback}`
- `goal.list`, `goal.add {text, every_s, at:"HH:MM", allow_actions}`, `goal.set {id, status: active|paused|done}`
- `memory.all`, `memory.set {key, value}`, `memory.delete {key}`, `rules.list`, `rules.delete {id}`, `audit.tail {limit}`, `tools.list`

`GET /api/events` (SSE, `data: <json>` lines). Event shapes (`event` field):

- `task` `{task}` — new task; `task_status` `{id, status, result?}`; `task_event` `{id, kind: tool_call|thought|review|escalated, data}`
- `tool` `{task_id, tool, args, decision, risk}`; `tool_done` `{task_id, tool, ok, preview}`
- `approval_requested` `{id, requirement, task_id, tool, args, reason, risk, review, choices:[{id,label}]}`; `approval_resolved` `{id, status}`
- `os` `{kind, text}`; `goal` `{id}`
- `task_status` also has `held` (true = finished, but its message waits, see below); `approval_requested` also has `pre`; `prefs` `{}`

## Background agents

`spawn_agent {background: true}` (lead agent only) queues a child task and returns its id at once; without the flag it blocks as before.

- A child is a task with a non-empty `parent`, `source` `agent`, in the parent's chat. It copies the parent's `proactive`, `allow_actions` and taint when created and never changes them. Agent-created tasks without a running parent have no `parent`, are read-only and get no handoff.
- When the parent and all its children have ended, the broker queues one turn with `source` `handoff` in that chat: `proactive=1, allow_actions=0`, tainted if any child was, its prompt holding the reports between the EXTERNAL CONTENT markers. It tells the human, or finishes with text starting `nothing` (hidden). `handoff` on a child row: `""` not delivered, `none` never will be, else the id of the handoff turn. Delivery is one database transaction, so it happens exactly once, also across restarts.
- Cancelling a parent cancels its unfinished children and no handoff follows. Cancelling one child leaves it out of the report of its siblings.
- Limits: 6 unfinished children per chat; 2 agent-created tasks run at once, apart from the 3 slots for everything else. Background agents and handoff turns cannot start background agents; background agents may use blocking specialists.
- Brain-only methods: `task.submit {prompt, role, parent}`, `task.claim {wait_s, background?}` (`true` agent-created tasks only, `false` all others, omitted either), `agents {task_id, action: list|cancel, id}` (children in the calling task's chat; a read-only turn may cancel only its own).

## Speaking first, inbox watch, people, briefings, pre-approvals

- `prefs.get` (agent too) `{quiet_from, quiet_to, daily_limit, notes, quiet_now, held}`; `prefs.set {quiet_from?, quiet_to?, daily_limit?, notes?}` (human only). Times are local `HH:MM`, `""` = no quiet hours; `daily_limit` 0 to 50. Defaults: 22:00 to 08:00, 3 a day.
- What counts: messages of `goal`, `trigger`, `hook` and `mail` turns, and `handoff` turns of work that began that way. Answers to the human and reports on work they asked for are never held. `tasks.delivery`: `''` not subject to limits, `shown`, `urgent`, `held`, else the id of the digest that delivered it.
- In quiet hours everything is held, urgent or not, and the `notify` tool is refused for these turns. Outside them, a result starting with `URGENT:` skips the daily limit, at most 5 a day. Held messages arrive as ONE turn with `source` `digest` when quiet hours end (08:00 when there are none); it counts as a message of that day but is itself never held back. One database transaction, so nothing is lost or repeated.
- Job `mail` (every 5 minutes): lists unread mail of accounts that work and whose `list` is `allow`; the first look only records. New mail goes fenced to one task: `source` `mail`, `role` `watcher`, `proactive=1, allow_actions=0`, tainted from the start, and the brain gives it the `connector` tool only. Errors back off per account from 10 minutes to 6 hours, without telling the human; a failed turn's mails are tried again on the same scale. State: setting `mail_watch`.
- Calendar methods on `gmail` and `outlook` accounts (connector tool, main calendar): `calendar_list {from,to}` -> `{events:[{id,title,start,end,all_day,location,notes,attendees}], more}`, `calendar_add {title,start,end,location,notes}`, `calendar_update {id,...}`, `calendar_delete {id}`. Reads `allow`, changes `ask`. Times without an offset are local; all-day events use dates and end on the first day after. Attendees cannot be given, and events that have any cannot be changed. `account.list` methods gain `reconnect` (true = this sign-in lacks the calendar scope; the call is refused with that advice before any approval is asked).
- Items: `person` (title = name, `body` markdown, `data.relation`; `item.list` omits `body`; the human may add, edit, delete), `day` (title = `YYYY-MM-DD`, one per day) and `briefing` (`data.goal`; deleted with its goal). `day` and `briefing` come only from jobs. The agent cannot write any of them; its `people` tool lists and reads. Memory upkeep writes `person` and `day` from the human's own messages; replaced text stays in `memory.history` under `person:NAME` / `day:DATE`. A deleted person is not brought back by upkeep (setting `people_deleted`).
- Job `briefings` (daily): one model call without tools per active goal that reported something since its last briefing.
- `preapprove {task_id, name, args}` (brain only; agent tool `preapprove {tool, args}`): shows the normal frozen card for an action that would need an approval. The row and the SSE event have `pre`, and `choices` holds only `allow_once` and `deny` (any other "allow" is taken as `allow_once`). It covers one run of exactly that payload by that task, for the reason shown, until the task ends, 24 hours pass or the broker restarts; used ones are audited as `ask:preapproved`. Every policy check still runs at execution. Not for clicks, keys, windows or process ids, which depend on the moment.

## AT-SPI helper `/usr/lib/piagent/a11y.py`

Called as `python3 /usr/lib/piagent/a11y.py '<json>'` inside the target user's session (env has `DBUS_SESSION_BUS_ADDRESS`, `WAYLAND_DISPLAY`). Uses `gi.repository.Atspi` (package `gir1.2-atspi-2.0`, `python3-gi`).

- `{"op":"tree","app":"<name filter or null>","max":400}` → prints JSON list of nodes `{path:"0/2/1", app, role, name, states:[...], actions:[...], text?, value?, bounds:[x,y,w,h]}`; `path` = child indices from the desktop root.
- `{"op":"act","path":"0/2/1","action":"click","text":null}` → do the named action (or set editable text when `text` is given); prints `{"ok":true}` or `{"ok":false,"error":"..."}`. Exit code 0 on handled errors.

## Model roles (defaults)

`watcher` local Ollama `qwen3:4b` (falls back to `operator`), `operator` `openai/gpt-6.2-sol`, `researcher` + `reviewer` + `coder` `openai/gpt-6.2-astra`, `hard` `anthropic/claude-opus-5.5`, `hardest` `anthropic/claude-fable-5.2`, all via Vercel AI Gateway (`https://ai-gateway.vercel.sh/v1`, key `AI_GATEWAY_API_KEY`).

## Accounts, providers, text drafts

Human-only RPC unless noted. No method ever returns a key, token or password.

- `account.list` (agent too) `[{id,title,kind,who,status,methods:[{name,description,writes,changed,permission}]}]`; kinds `mcp`, `gmail`, `outlook`, `imap`, `chatgpt`
- `account.presets`; `account.connect {preset | url,title, client_id?,client_secret?, origin}` -> `{auth_url}` or `{connected}`; `account.finish {url}`; `account.add_mail {email,password,imap_host?,smtp_host?}`; `account.permission {id,method,permission}`; `account.review {id}`; `account.remove {id}`
- `GET /oauth/callback` finishes a sign-in. Not token-gated: the random single-use `state` (15 minutes) binds it to `account.connect`
- The agent calls accounts with the `connector` tool: `{service: account id, method, params}`. Mail reading defaults to `allow`, everything else to `ask`. A remote tool whose definition changed is blocked until `account.review`
- `provider.list|key|models|add|remove`, `role.list`, `role.set {id,provider,model}` (empty provider = default)
- `item.add {kind:"text_draft", title, body, data:{to}}`; status `new|sent|dismissed`, set by the human only
- SSE: `accounts` `{}`
