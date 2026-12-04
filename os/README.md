# Pi Agent OS image

The image adds the Pi Agent services and tools to the Raspberry Pi OS Trixie
desktop. The human account is `pi` (`PI_USER` changes it). The unprivileged `agent` account has its
own headless Wayland desktop and runs the brain and coding CLIs.

## Build and flash

1. From Linux or WSL, install Git, rsync, binutils, and Docker with a running
   daemon that supports privileged containers. Keep the pi-gen checkout at
   `upstream/pi-gen` and run `bash build/build-image.sh` from the project root.
   Set `FIRST_USER_PASS` in the environment for unattended builds, or enter
   it at the hidden prompt. The image enables password SSH for `pi`.
2. The script uses `build/out/aarch64/agentd` or calls
   `build/build-agentd.sh aarch64` to create it. It copies the binary into the
   stage and rsyncs pi-gen into `$WORK_DIR/pi-gen`. The `WORK_DIR` default is
   `$BUILD_DIR` (`~/piagent-build`); use a writable absolute path without spaces on
   other hosts. The official pi-gen `master` branch builds armhf. When that
   is the local checkout, the script caches the official `arm64` branch at
   `$WORK_DIR/pi-gen-arm64` for this build.
3. Defaults are `en_US.UTF-8`, US keyboard, and `Etc/UTC`. Set
   `LOCALE_DEFAULT`, `KEYBOARD_KEYMAP`, `KEYBOARD_LAYOUT`, or
   `TIMEZONE_DEFAULT` to override them. To resume an interrupted run, set
   `CONTINUE=1` and keep the same workspace, image settings, password, and
   Docker container name.
4. Select the printed `pi-gen/deploy/piagentos-agent.img.xz` in Raspberry Pi
   Imager under **Use custom**, select the Pi's SD card or USB drive, and write
   it. Boot the Pi and log in as `pi` with the build-time password.

## Stage and services

`stage-agent` starts from stage4. `00-packages` installs the OS dependencies
and builds the checksum-pinned `lswt` release, which is missing from the
Debian and Raspberry Pi Trixie package indexes. `pipewire-bin` provides
`pw-play` and `wireplumber` provides `wpctl`. `01-agent` installs the
binary, users, broker policy, configuration, and services. `02-desktop`
adds the launcher and file action.

| Unit | Purpose |
| --- | --- |
| `piagent-broker` | Root broker for policy, tools, D-Bus, and the web UI and MCP on port 47800. It creates the socket and tokens. |
| `piagent-brain` | Runs the agent brain as `agent` with the systemd sandbox. The agent has no sudo grant. |
| `piagent-desktop` | Supervises the headless compositor, Chromium (CDP on 9222), WayVNC (5901), and noVNC via websockify (6080). It uses the lingering login manager's session bus and `/run/user/<uid>` so the broker and AT-SPI tools can discover the same desktop. |
| `piagent-firstboot` | Waits up to two minutes for the npm registry, installs both coding CLIs as `agent`, and registers the broker MCP endpoint. It leaves setup pending when offline. |
| `piagent-ollama` | Enabled by firstboot only if requested. It runs Ollama on loopback port 11434 under a dynamic service user. |

On Raspberry Pi OS, `labwc-pi` starts labwc with `--merge-config`. The stage
adds Super+Space to the existing system `rc.xml` and keeps the user's
`~/.config/labwc/rc.xml` precedence. The **Pi Agent** app in the menu is also
available if the user has assigned the shortcut elsewhere. In PCManFM,
right-click a file and choose **Ask the agent about this**.

## First boot

- Use `sudoedit /etc/piagent/keys.env` and set the keys for your configured
  providers. The defaults use `AI_GATEWAY_API_KEY`. Apply the changes with
  `sudo systemctl restart piagent-broker`.
- Check setup with `journalctl -u piagent-firstboot`. The next boot retries
  an offline or failed setup. To retry now, run
  `sudo systemctl start piagent-firstboot`.
- To install Ollama, set `OLLAMA=1` in
  `sudoedit /etc/piagent/firstboot.conf`; the default model is `qwen3:4b`.
  If firstboot has already finished, remove the completion marker with
  `sudo rm /var/lib/piagent/.firstboot-done` and start the firstboot unit
  again. Setup downloads the official arm64 release archive and pulls the
  configured model.
- The coding CLIs pick up the broker's MCP bearer token in the agent login
  shell. Sign in to each CLI as `agent` if you want it to use its own account
  credentials. For a shell on the Pi, use `sudo -iu agent`.

## Watch the agent's desktop

Press **Super+Space** or open **Pi Agent** for the broker UI. To view the
agent's desktop directly on the Pi, open
`http://127.0.0.1:6080/vnc.html?autoconnect=1`. From another machine,
forward the noVNC port over SSH:

```sh
ssh -N -L 6080:127.0.0.1:6080 pi@piagent.local
```

Then open the same URL on your machine. The VNC and noVNC endpoints are
loopback-only and have no independent login.

## Tailscale access

On a Pi already joined to Tailscale, set `tailscale_users` under `[general]`
in `/etc/piagent/agent.toml` to the exact permitted Tailscale login names,
then restart `piagent-broker`. Publish the broker's Tailscale-only socket
from the Pi:

```sh
sudo tailscale serve --bg unix:/run/piagent/web-ts.sock
```

Open the HTTPS URL reported by `tailscale serve status` while signed in as an
allowed user. The web socket accepts Tailscale identity headers. For remote
screen access, use the SSH tunnel above over the Pi's Tailscale address.
