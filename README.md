# Pi Agent OS

Raspberry Pi OS with an always-on AI agent team built into the operating system: a root broker that starts at boot, its own Linux user, desktop and browser, D-Bus/CLI/hotkey/phone access, and a policy layer the agent cannot rewrite. Models: GPT-6.2 Sol and Astra, Claude Opus 5.5 and Fable 5.2 through Vercel AI Gateway, plus a local model through Ollama.

- How it works and what access it has: [docs/PLAN.md](docs/PLAN.md)
- What we learned from Claude Duet, Meta Muse, OpenAI Dots and the Fable OS experiment: [docs/RESEARCH.md](docs/RESEARCH.md)
- Exact paths, users, ports, APIs: [docs/INTERFACES.md](docs/INTERFACES.md)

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
git clone --depth 1 https://github.com/RPi-Distro/pi-gen.git upstream/pi-gen
build/build-agentd.sh aarch64          # Rust binary for the Pi (Docker cross-compile)
build/build-image.sh                    # full image via pi-gen in Docker (WORK_DIR defaults to ~/piagent-build)
```

On Windows with only Docker: `build/build-image-docker.sh` (image lands in `~/piagent-build\deploy`, the `pi` password in `~/piagent-build\CREDENTIALS.txt`).

Tests: unit `cd agentd && cargo test` (Linux/Docker) · end-to-end `tests/e2e/run.sh` · boot the built image in a VM and smoke-test it: `FIRST_USER_PASS=... build/qemu-virt-boot.sh <image.img>` · quick re-patch of a built image: `build/patch-image.sh <image.img>`.

## First boot
1. Flash the image, boot, sign in as `pi`.
2. Put a key in `/etc/piagent/keys.env` (`AI_GATEWAY_API_KEY=...` covers every model), then `sudo systemctl restart piagent-broker`.
3. Press **Super+Space** and talk to it, or run `agent "what's using my CPU?"` in a terminal.
