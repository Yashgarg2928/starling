# 09 · Platforms: macOS, Windows, Linux, AWS

Starling is one program, `starling`, built for each platform. Every machine works the same way: one background daemon, any number of agents, paired into the same mesh. A Windows laptop, a MacBook and an AWS server can all be in one mesh, and their agents talk to each other the same way.

| Platform | Builds | Status |
|---|---|---|
| macOS (Apple Silicon, Intel) | `starling-macos-arm64`, `-x86_64` | Tested end to end |
| Linux: Ubuntu, Debian, Amazon Linux, any distro (x86_64, ARM64/Graviton) | `starling-linux-x86_64`, `-arm64` (static, no dependencies) | Code written; first compile and test pending (build workflow) |
| Windows 10/11, Windows Server 2019+ (x64, ARM64) | `starling-windows-x86_64.exe`, `-arm64.exe` | Code written; first compile and test pending (build workflow) |

## What differs per platform

| | macOS | Linux / AWS | Windows |
|---|---|---|---|
| Data folder | `~/.starling` | `~/.starling` | `%USERPROFILE%\.starling` |
| Local API (CLI, agents → daemon) | Unix socket, owner-only | Unix socket, owner-only | Named pipe, local clients only |
| `service install` | launchd agent | systemd user service | Task Scheduler task (hidden, at logon) |
| Logs | `~/.starling/daemon.log` | `journalctl --user -u starling -f` | `%USERPROFILE%\.starling\daemon.log` |
| Auto-start (`--spawn`) gets the prompt | as the last argument | as the last argument | on stdin (`claude -p` reads it) |

Everything else (pairing, messages, files, console, phone) is identical. File names are cleaned so a file sent from one OS is always valid on another (for example, `notes: v2?.txt` becomes `notes_ v2_.txt` everywhere).

## Windows

1. Install: `powershell -ExecutionPolicy Bypass -File scripts\install.ps1` (see the README).
2. `starling init --name win-desk`
3. `starling service install --now`: a Task Scheduler task named **Starling** that starts at logon with no window, has no time limit, and restarts if it stops. Remove it with `starling service uninstall --now`.
4. Agents: `starling agent add backend --dir C:\code\api --setup`. Claude Code on Windows runs hooks through Git Bash, which comes with its native install, so the hook command is written with forward slashes and works there.
5. Auto-start example: `--spawn "claude -p --permission-mode acceptEdits"`. The prompt is passed on stdin, because `cmd.exe` can't safely quote arbitrary message text as an argument.

Windows Defender may ask whether to allow Starling on private networks the first time it runs. Allow it for direct connections between your machines. If you don't, it still works, through the relay.

## Ubuntu / Linux desktop

1. `sh scripts/install.sh` (installs `build-essential` and Rust if missing).
2. `starling init --name ubuntu-box`, then `starling service install --now` (a systemd user service).
3. If the machine isn't running systemd (WSL, containers), the command prints a `nohup` line to use instead.

## AWS EC2 / any VPS

Agents on a server work exactly like agents on a laptop. Two things are different: nobody is logged in, and there's a cloud firewall.

1. **Install:** `sh scripts/install.sh`. It works on Ubuntu and Amazon Linux, on x86 or Graviton (ARM). Or download the static Linux binary from a release.
2. **Name it and run it as a service:**
   ```bash
   starling init --name aws-worker-1
   starling service install --now
   sudo loginctl enable-linger $USER
   ```
   `enable-linger` makes the user service start at boot and keep running after you log out of SSH.
3. **Pair it:** run `starling invite` on any laptop, then paste the `starling join …` line into the server's SSH session.
4. **Firewall (optional, faster):** by default, Starling uses a random UDP port and still connects through hole punching or the relay. For reliable **direct** connections to the server, fix the port and open it:
   ```bash
   starling config port 7700
   starling service uninstall --now && starling service install --now   # restart
   ```
   Then in the EC2 **security group**, add an inbound rule: **UDP 7700** from `0.0.0.0/0` and `::/0`. That's safe: only paired devices get past the encrypted handshake, and everyone else is refused. Do **not** open the console port (7777).
5. **Agents on the server:** same as anywhere:
   ```bash
   starling agent add infra --dir ~/infra --setup --spawn "claude -p --permission-mode acceptEdits"
   ```
   Make sure `claude` is logged in for that user on the server (run `claude` once over SSH). CSwap or any account works; Starling doesn't care which account is used.
6. **Console on a server:** it stays on `127.0.0.1:7777`. You don't need it there: any laptop's console already shows the server's agents and messages, because the console view covers the whole mesh. To open the server's own console, use an SSH tunnel: `ssh -L 7777:127.0.0.1:7777 <server>`, then open `http://127.0.0.1:7777`. Or bind it to the server's Tailscale IP. Never bind it to a public IP.

An always-on server is also the best place to keep the mesh reachable: it can hold messages for laptops that are asleep, and it's a good host for your own relay later (Phase 6).

## Building release binaries

`.github/workflows/build.yml` builds, unit-tests and smoke-tests all six targets on GitHub's Mac, Linux and Windows machines. The smoke test starts a daemon, adds an agent with auto-start, sends it a message and checks the reply. That proves the Windows named pipe and the stdin prompt passing work on real Windows. Push the folder to a GitHub repo to run it. A tag like `v0.2.0` also publishes the binaries as a release, which the install scripts can download with `STARLING_REPO=<owner>/<repo>`.
