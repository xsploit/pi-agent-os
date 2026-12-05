<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/logo-dark.png">
    <img src="docs/brand/logo-light.png" alt="Tuse" width="220">
  </picture>
</p>

<h3 align="center">An AI that lives on your Raspberry Pi and never switches off.</h3>

<p align="center">
  It watches your mail, keeps your reminders, works through its own errands in the background,
  and taps you on the phone when something needs you. It asks before it acts, and your passwords never reach it.
</p>

<p align="center">
  <img alt="Raspberry Pi 5" src="https://img.shields.io/badge/Raspberry%20Pi-5-c51a4a?logo=raspberrypi&logoColor=white">
  <img alt="Written in Rust" src="https://img.shields.io/badge/core-Rust-b7410e?logo=rust&logoColor=white">
  <img alt="Signed updates" src="https://img.shields.io/badge/updates-signed%20OTA-0a7cff">
  <img alt="Unofficial" src="https://img.shields.io/badge/status-unofficial-555">
</p>

<p align="center"><img src="docs/brand/screens.png" alt="Tuse on a phone: working on a request, a reply with a reminder card, goals, and notification settings" width="100%"></p>

> **Unofficial and unsupported.** This is a personal project shared as is: no releases, no support, no promises. Anything an AI tells you about it may be wrong; the code and [AGENTS.md](AGENTS.md) are the source of truth.

## What it does

- **Always on.** Goals that run on a schedule, watchers on your inbox and events, one-time reminders. It speaks up only when it finds something worth your time, inside your quiet hours and a daily limit you set.
- **On your phone.** Install the app from your Pi, get notifications encrypted end to end, answer with one tap, or call it and talk.
- **Shows its work.** Every reminder it sets, file it saves, email it sends or app it uses appears as a card under its reply. The Pi writes those cards, not the agent, so they cannot be faked.
- **Asks first.** Risky actions wait for your OK, with a second model's opinion attached. The rules live in a root process the agent cannot rewrite.
- **Your accounts stay yours.** Passwords and sign-ins stay in the broker. The agent works with placeholders and never sees the real thing.
- **Its own computer.** A Linux user, a desktop and a browser of its own on the Pi, so it can get things done without touching yours.
- **Any model.** Your ChatGPT plan (sign in, no key), Claude with your Anthropic key, Meta's models, any OpenAI-compatible provider, Vercel AI Gateway, or a local model through Ollama. Pick one per job in Settings.

## Meet the raspberry

<p align="center"><img src="docs/brand/mascot-strip.png" alt="The Tuse raspberry: standing, at a laptop, thinking, searching, coding, cheering, and asking" width="100%"></p>

Unless you give it another face, your agent is the raspberry, and it shows what it is doing: at the laptop while it works, waving a "!" when it needs your OK, asleep when the Pi is offline.

## Under the hood

Raspberry Pi OS with the agent built into the operating system: a root broker that starts at boot, the agent's own Linux user, desktop and browser, phone and voice access, and a policy layer the agent cannot rewrite.

- How it works and what access it has: [docs/PLAN.md](docs/PLAN.md)
- What we learned from other agent products: [docs/RESEARCH.md](docs/RESEARCH.md)
- Exact paths, users, ports, APIs: [docs/INTERFACES.md](docs/INTERFACES.md)
- The web UI and its API: [docs/DESIGN.md](docs/DESIGN.md)
- AI agents setting this up for someone: [AGENTS.md](AGENTS.md)

## Layout

| Path | What |
|---|---|
| `agentd/` | the Rust core (one binary: `agentd broker`, `agentd brain`, `agent` CLI) |
| `agentd/web/index.html` | chat, approvals, goals, memory, activity, agent-screen UI |
| `os/stage-agent/` | pi-gen stage that bakes the agent into the image |
| `build/` | cross-compile and image build scripts |
| `tests/e2e/` | end-to-end tests with a scripted model in a container |
| `upstream/pi-gen` | Raspberry Pi's image builder (cloned, not committed) |

## Build

```bash
build/build-agentd.sh aarch64          # Rust binary for the Pi (Docker cross-compile)
build/build-image.sh                    # full image via pi-gen in Docker (Linux or WSL)
build/build-image-docker.sh             # the same with only Docker (also from Git Bash on Windows)
```

Everything lands in `~/piagent-build` (images in `deploy/`, a generated login password in `CREDENTIALS.txt`).

### Make it yours

Every build setting is an environment variable; nothing names a person or a machine.

| Variable | Default | What |
|---|---|---|
| `BUILD_DIR` | `~/piagent-build` | where images, keys and the password file go |
| `PI_USER` | `pi` | the human's login on the Pi |
| `PI_HOSTNAME` | `piagent` | the Pi's network name |
| `FIRST_USER_PASS` | generated | the login password |
| `LOCALE_DEFAULT`, `KEYBOARD_KEYMAP`, `KEYBOARD_LAYOUT`, `TIMEZONE_DEFAULT` | `en_US.UTF-8`, `us`, `English (US)`, `Etc/UTC` | language, keyboard, time zone |
| `UPDATE_PUB` | the project's release key | the public key your Pi trusts for updates (see below) |

Settings for one machine can go in `build/local.env` (ignored by git), for example `BUILD_DIR=/data/piagent-build`.

The agent's name, voice, personality, models and connected accounts are not build settings: the owner picks them in the web UI after first boot.

### Your own updates

Images trust updates signed by the project's release key. To ship your own:

```bash
openssl genpkey -algorithm ed25519 -out ~/piagent-build/update-key.pem
openssl pkey -in ~/piagent-build/update-key.pem -pubout -out ~/piagent-build/update.pub
UPDATE_PUB=~/piagent-build/update.pub build/build-image.sh
HOST=my-pi build/publish-update.sh       # signs with update-key.pem and drops it on the Pi
```

Keep `update-key.pem` private: whoever has it can update every Pi that trusts it.

### Tests

Unit `cd agentd && cargo test` (Linux/Docker) · end-to-end `tests/e2e/run.sh` · web UI `tests/ui/verify.py` against `tests/ui/mock.mjs` · boot the built image in a VM and smoke-test it: `FIRST_USER_PASS=... build/qemu-virt-boot.sh <image.img>`.

## First boot

1. Flash the image with Raspberry Pi Imager (**Use custom**), boot, sign in with the user and password from the build.
2. Open the agent from the desktop or press **Super+Space**. In Settings, sign in with your ChatGPT plan or add a key for another provider.
3. Connect what you want it to use (Gmail, Outlook, Google Calendar and more) from Settings or just ask it; every sign-in happens on the service's own page.
4. For your phone: join the Pi to Tailscale and open its address, or install the Android app.
