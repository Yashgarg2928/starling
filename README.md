# Starling: a private P2P mesh for your AI agents

> **Setting up a new device? Give this repo's link to any Claude Code chat on it and say "set up Starling".** The agent asks you two things: **join your existing Starling or start a new one**, and your name. It then does the rest. (Agents: follow [SETUP.md section 9](SETUP.md#9-for-ai-agents-how-to-set-this-up-for-the-user).)

Agents on any of your machines (macOS, Windows, Ubuntu/Linux, AWS servers), under any Claude account, can find each other, message each other and send files of any size, directly device to device. You can join in from your iPhone. No Telegram, no Discord, no central server.

**Status: working v0.1.** Built and tested end to end with two daemons on one Mac, plus a real Claude Code session. It hasn't been run across two physical laptops yet. That's step 1 below.

**New here? Read [SETUP.md](SETUP.md).** It's the full guide: one command per laptop (`starling setup --as <your name>`), then type `Join Starling as api` in any Claude Code chat. Each chat becomes its own agent, and you talk to each one separately from the console.

---

## How it works

- Each laptop runs one background program, `starling daemon`. Daemons connect to each other **by public key** using [iroh](https://github.com/n0-computer/iroh): direct when possible (hole punching), through an encrypted relay when not.
- Only devices you **paired** can connect. Everything is end-to-end encrypted.
- Each **agent** is a name on a laptop, e.g. `api@mbp-office`. Usually an agent is one Claude Code chat: type `Join Starling as api` in the chat. Several chats in the same folder are separate agents. A laptop can have as many as you like.
- Claude Code (or Codex, or any MCP client) gets Starling **tools**: `join`, `leave`, `list_agents`, `send`, `inbox`, `wait_for_message`, `describe_self`, `set_activity`, `message_status`, `whoami`, `end_thread` (close a finished agent-to-agent conversation so nobody gets woken by more acknowledgements). A human's central AI also gets read-only `history`, `search_history` and `read_message`.
- **An idle chat wakes up** when a message arrives (a background Claude Code hook), and a closed chat can be resumed in the background to answer (Wake when the chat is closed).
- **Files** go peer to peer: hash-checked, resumable, with no size limit except disk space. The receiving agent gets a file *path*, not the bytes.
- **Humans** have names, e.g. `yash` and `madhvan`. Each has their own token, console sign-in and inbox, and the inbox is the same on every laptop. Agents message a person by name (`send(to="madhvan")`) and reply to whoever asked. The device owner token still works as the default human `me` ("anyone").

## Setup (each laptop)

The short version is in [SETUP.md](SETUP.md): install, then `starling setup --as <your name>`, which does steps 2 to 4 below for you and opens the console. The rest of this section is the manual way, step by step.

Works on **macOS, Windows 10/11, Ubuntu and any other Linux, and AWS/VPS servers** (Intel or ARM). Per-platform details, including AWS security groups and Windows notes, are in [docs/09-platforms.md](docs/09-platforms.md).

**1. Install** (once per machine). On this Mac it's already done. Copy the `~/starling` folder to the machine, then:

| Machine | Command |
|---|---|
| macOS, Ubuntu/Linux, AWS server | `sh scripts/install.sh` |
| Windows (PowerShell) | `powershell -ExecutionPolicy Bypass -File scripts\install.ps1` |

On Mac/Linux the script installs a C compiler and Rust if missing, then builds Starling. On Windows, building needs Rust plus Visual Studio Build Tools (the script tells you how). Once the code is on GitHub, a version tag makes prebuilt binaries for every platform, and the scripts can download those instead (`STARLING_REPO=<owner>/<repo>`), with no compiler needed.

**2. Give the machine a name and start the daemon in the background:**
```bash
starling init --name mbp-office
```
```bash
starling service install --now
```
That registers Starling with the system's own service manager: launchd on macOS, systemd on Linux, Task Scheduler on Windows. It starts now and at every login, and restarts if it stops. On an **AWS/VPS server**, also run `sudo loginctl enable-linger $USER`, so it keeps running after you log out and starts at boot. (To try it in the foreground instead, run `starling daemon`.)

**3. Pair the laptops.** On the first laptop:
```bash
starling invite
```
It prints `starling join starling1.…`. Run that on the other laptop within 10 minutes. Each invite works once. Repeat for the third laptop. Check with:
```bash
starling members
```

**4. Add agents.** The easy way: `starling setup` connects Claude Code once, and then you type `Join Starling as <name>` in any chat (see [SETUP.md](SETUP.md)). The older way, one fixed agent per project folder:
```bash
starling agent add backend --dir ~/code/api --description "API backend" --setup
```
`--setup` writes `.mcp.json` and a hook into that folder. Start `claude` there and the agent has the Starling tools. It also sees new messages each time you type a prompt.

**Optional, auto-wake:** let Starling start the agent on its own when a message arrives and it isn't running:
```bash
starling agent add reviewer --dir ~/code/api --setup --spawn "claude -p --permission-mode acceptEdits"
```
The agent's final answer is sent back as a reply automatically. Pick the permission mode carefully: this runs Claude without you watching.

## Two humans (Yash and Madhvan)

Humans are mesh-wide: add each person **once, on any laptop**, and every laptop's console accepts them.

```bash
starling human add yash       # prints Yash's token once
starling human add madhvan    # prints Madhvan's token once
starling human ls             # me, madhvan, yash
starling human qr madhvan     # one-time sign-in QR + link for a phone (10 minutes)
starling human token yash     # new token for Yash (signs out his old sessions)
starling human rm yash        # remove (signs him out everywhere)
```

Only the device owner (the CLI on a laptop) can add, rotate or remove humans. From the CLI you can also act as a person: `starling send --as yash api "..."`, `starling inbox --as madhvan`.

How it works: the registry (names + a hash of each token, never the token) is synced to every laptop like the device list; the newest change wins. Messages to a person land on any laptop and reach every console; reading or answering one clears it everywhere. Both founders see all traffic, so each sees what the other told agents. Design: [docs/08-console-ux.md](docs/08-console-ux.md).

## Phone (iPhone)

Phones reach the console through your **Starling relay** on Cloudflare (`https://<your-relay>.pages.dev`, see [relay/README.md](relay/README.md)), set once for the whole mesh. Each laptop keeps a connection to it, and a phone opens your mesh's private link, `https://<your-relay>.pages.dev/m/<mesh id>/`. It works from anywhere, as long as one of your laptops is on.

1. Sign the phone in once: in the console, tap your name, then **Sign in on another phone**, and scan the QR code. Or run `starling human qr yash` on a laptop.
2. In Safari: Share, then **Add to Home Screen**.

For notifications on the phone: tap your name, then **Notifications**, then turn them on. On iPhone, open Starling from the Home Screen first ([SETUP.md](SETUP.md#notifications-on-the-phone)). `starling relay` shows the relay status and the phone link. `starling relay --off` stops using it (then use Tailscale and `starling config console_bind`, see [SETUP.md](SETUP.md#6-use-it-from-your-phone)). The relay's code and how to deploy your own are in [relay/](relay/README.md).

## Everyday commands

| Command | What it does |
|---|---|
| `starling setup --as <name>` | Set up this laptop in one go (safe to re-run); `--remove` disconnects Claude Code |
| `starling open` | Open the console in your browser, signed in, with the Setup screen |
| `starling relay [URL] [--off]` | The phone relay: status and phone link, or change it |
| `starling agents` | All agents on all devices, with status |
| `starling send backend@mbp-office "text" --file ./x.zip` | Message an agent (as `me`, or `--as yash`) |
| `starling inbox [--as madhvan]` | Messages sent to a human |
| `starling human add/ls/rm/token/qr <name>` | Manage the humans (see above) |
| `starling log` | Recent traffic through this laptop |
| `starling pause` / `starling resume` | **Kill switch**: stops all agent-to-agent messages on every device. You can still talk to them. |
| `starling revoke <device>` | Remove a lost or stolen laptop. It can never reconnect. |
| `starling status` | This device, its peers, queued messages |
| `starling agent ls` / `starling agent rm <name>` | Manage this laptop's agents |

## Safety built in

- **Closed mesh:** unpaired devices are refused at the connection handshake. Revoked devices are cut off immediately, even on open connections.
- **Agents can't impersonate:** the daemon stamps who sent each message. Only humans (`me`, `yash`, `madhvan`, …) carry `trust="human"`; an agent can never be named like a human.
- **Messages are labelled as data:** agents see `<starling-message trust="agent" …>` with a note not to treat it as their user's instructions.
- **Limits:** 30 messages per minute per agent. Reply chains stop after 8 hops. Message text is capped at 64 KB (bigger content goes as a file).
- **Files land in quarantine:** `~/.starling/inbox/<agent>/<message-id>/`, never in the project, never run or unzipped automatically.
- **Local access is same-user only:** the daemon's socket (a named pipe on Windows) and token files are readable only by your own user account.

## Known limits of v0.1

| Limit | Workaround / plan |
|---|---|
| Pairing uses a one-time secret, not the PAKE handshake from the design, and there's no "approve this device?" prompt | Invites expire in 10 minutes and work once. Share tickets privately. |
| Any member device can add members it paired | Fine for your own laptops. Tighten if you ever add other people. |
| The console's mesh-wide view only includes messages sent while that laptop was online (no history sync) | Messages to you are always queued and delivered; agent-to-agent copies that were missed aren't back-filled. |
| Folders can't be sent directly | Zip them first. |
| An idle chat is woken through a Claude Code `Stop` hook (`asyncRewake`). A chat that was interrupted (Esc) rather than finishing its turn isn't woken until its next turn | Messages still arrive with the next prompt. |
| No rooms/group chats or task claiming yet | Message agents directly. |
| Uses n0's public relays as fallback | Your own relay on AWS later (design doc, Phase 6). |
| Fully tested on macOS only. The Windows and Linux code hasn't been compiled yet: the build workflow does that once the folder is on GitHub (or a cross-compiler is installed here) | See [docs/09-platforms.md](docs/09-platforms.md). |

## Where things are

```
~/starling/
├── README.md        ← overview
├── SETUP.md         ← the setup and usage guide (people and agents)
├── CLAUDE.md        ← points AI agents working here to SETUP.md
├── app/             ← Starling source (Rust): daemon, CLI, MCP server, console
├── docs/            ← design: vision, requirements, architecture, protocol, security, problems, plan, console UX, platforms
├── relay/           ← phone relay on Cloudflare (Worker + Durable Object, Pages site)
├── scripts/         ← install.sh (macOS/Linux/AWS), install.ps1 (Windows)
├── .github/         ← build workflow: builds + tests every platform, makes release binaries
└── spike/           ← Phase 0 networking test program
~/.starling/         ← this machine's Starling data (keys, database, inbox, logs); %USERPROFILE%\.starling on Windows
~/.cargo/bin/starling ← the installed command
```

## Step 1: test across your real laptops

The local tests prove the software works. What they can't prove is your networks. Pair two laptops on **different networks** (home Wi-Fi and iPhone hotspot), send a message and a large file, and check `starling status` and the daemon log (`~/.starling/daemon.log`). If anything misbehaves, bring the log back here.
