# How the always-on computer agents work (research, Dec 2026)

What we studied before building Pi Agent OS, and what we took from each.

## Claude Duet (Anthropic, research preview Oct 21 2026)
- Runs on **its own cloud computer and browser**, so jobs continue when your devices are off. Clients: iOS, Android, claude.ai. [claude.com](https://claude.com/resources/articles/claude-duet), [flaviocopes](https://flaviocopes.com/claude-duet/)
- Proactive: a morning brief, checks connected accounts every few hours, notifies on completion. Inherits Claude memory, skills and 6,000+ connectors.
- Safety: auto-mode classifier approves routine actions; a classifier blocks the most sensitive data (card numbers, government IDs); **send/pay/sign/delete show the exact action and need approval**; trading and inter-account transfers are blocked even if approved. The agent never sees passwords or tokens (Managed Agents vault design: secrets substituted at egress).
- **Taken:** money movement hard rules, card-number block, exact-action approvals, secrets by placeholder.

## Meta Muse (Sept 2026) — the most detailed public design
Sources: [Meta security post](https://muse.ai/blog/security-and-safety-for-ai-agents-our-approach-with-muse), [ContextOS review](https://contextosai.com/blog/meta-muse-harness-architecture-security-review), [sys-dissect runtime analysis](https://github.com/sys-dissect/meta-muse-sandbox-architecture), the local `muse-code` CLI on this PC (`muse sandbox windows check`, `muse schema generate-ts`), and **Muse describing itself** ([docs/research/muse-self-description.md](research/muse-self-description.md)).
- One Linux VM per user (Ubuntu 24.04, 4 vCPU/8 GB, `htch-runtime`). Home dir is the only durable layer; the VM is replaced roughly hourly, so everything is designed to be killed and resumed.
- **Two security domains:** the agent runs in a systemd-nspawn cell; **Sentinel**, a host-side service, is the sole authority over connector actions and network egress ("Muse proposes; only Sentinel grants"). Egress goes through a proxy that checks host, resolved IP (SSRF), method, path.
- **Credentials:** `hatch-authd` holds them; the agent only gets surrogate tokens / `[credential:uuid]` references; the real value is swapped in at the boundary after authorization. One-time codes and reset links are stripped from mail.
- **Permissions:** every connector method resolves to allow/ask/deny (manifest defaults, user overrides). Approval cards freeze the exact payload; grants scoped once/session/task/forever; pre-approvals bound to a payload hash plus owning job. The agent cannot edit its own policy.
- **Taint tracking (eBPF):** processes that read user data lose auto-allow for network egress.
- **Always-on:** crons (fresh agent turn per run, owner goal, completion condition, delivery target), hooks (poll scripts that print silent/wake), systemd services, goals as durable state, nightly memory/skill jobs, a feed.
- **Memory:** MEMORY.md + daily logs + a claim store with provenance and supersession.
- **Browser:** a separate planner agent drives a real Chromium; the main agent sends a self-contained assignment and answers questions by id; human can watch/take over (takeover pauses, hand-back resumes). No page JavaScript for the model.
- **No general computer use** on purpose: "structured interfaces first, the browser agent as the one sandboxed fallback, pixel-level desktop control never."
- Its CLI (`muse-code`) runs tool commands as dedicated restricted OS users with firewall-scoped network, and has approvals with scopes, denial feedback to the model, a pre-review stage, goals, an event inbox, sub-agents.
- **Taken:** almost all of it — broker/brain split (Sentinel), payload-frozen approvals with scopes + denial feedback + pre-review, taint-lite, placeholder secrets, external-content fencing, browser-agent with assignment interface, hooks/goals/inbox, crash-safe re-queue, structured-first tool order, pixels off by default.

## OpenAI Dots (DevDay, Sept 29 2026)
- Always-on agents inside ChatGPT, each with **its own Linux + Chrome computer**; you can open its screen and **take over**. Local-machine access is off by default and revocable. [DataCamp](https://www.datacamp.com/blog/openai-dots), [Dataist](https://dataist.ai/news/openais-dots-put-always-on-agents-on-their-own-cloud-computers/)
- "Proactive research" mode is **read-only** (cannot send, change, or drive the browser). Custom rules: act / act if pre-approved / ask / hand off. Auto-review checks account-affecting actions. Hands coding to Codex.
- **Taken:** background work is read-only unless a human enables actions for that goal; its own screen with takeover; hand-off to coding engines.

## Claude Fable 5.2 builds an OS (Anthropic experiment, Nov 2026)
- An engineer gave Fable 5.2 an empty folder; it coordinated 1,000+ subagents for 8 days and produced a prototype OS (kernel, drivers, file storage, windowing, login, installer, built-in Claude). Never released. [Anthropic](https://www.anthropic.com/claude-fable-and-mythos-5-2), [Interesting Engineering](https://interestingengineering.com/ai-robotics/anthropic-claude-fable-5-2-operating-system)
- The documented sibling run (1,000 agents formalizing Fermat in Lean) shows the harness: one lead + helpers, coordination only through Git + a shared database (announce/assign/notes/subtasks/landed), per-agent microVM with no network except a gateway that stamps identity and holds credentials, a fail-closed classifier on every shell command, offline monitoring. [claude.dev](https://claude.dev/blog/safely-scaling-multi-agent-teams-with-fable-5-2/)
- **Taken:** a gateway that is the only path out and stamps caller identity (our broker uses kernel-verified uids); team structure with a lead and parallel specialists; classifier-before-execute (our policy + reviewer pre-check).

## Vercel AI Gateway and Vercel Sandbox
- AI Gateway: one OpenAI-compatible endpoint `https://ai-gateway.vercel.sh/v1`, key `AI_GATEWAY_API_KEY`, model ids like `openai/gpt-6.2-sol`, `openai/gpt-6.2-astra`, `anthropic/claude-opus-5.5`, `anthropic/claude-fable-5.2` (verified against the live catalog). Budget overruns return 402.
- [Vercel Sandbox](https://vercel.com/docs/sandbox): Firecracker microVMs, persistent by default, per-agent Linux users, network policy, credentials Vercel injects, millisecond start, active-CPU pricing. **Planned use:** an optional second "cloud computer" for heavy or risky jobs (builds, untrusted code), next to the Pi itself.

## Raspberry Pi OS
- Built by [pi-gen](https://github.com/RPi-Distro/pi-gen) from Debian packages; current release is **trixie**, desktop is **labwc** (wlroots Wayland). That decides the control layer: wlroots protocols (`wlrctl`, `lswt`, `wtype`, `grim`), AT-SPI for accessibility, systemd, NetworkManager, PipeWire, Chromium with DevTools.
