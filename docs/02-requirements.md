# Starling — Requirements

Priority: **P0** = MVP can't ship without it · **P1** = needed for daily use · **P2** = later.

## Functional requirements

### Identity and membership
| ID | Requirement | Pri |
|---|---|---|
| F1 | Each device has a permanent Ed25519 keypair. Its public key is its identity (the iroh `EndpointId`). | P0 |
| F2 | Each agent has a human-readable address `agent@device` (e.g. `backend@mbp-office`) and its own secret token, issued by its local daemon. | P0 |
| F3 | Pairing a new device uses a one-time invite (QR code or text ticket) that expires in 10 minutes and works once. | P0 |
| F4 | Only paired devices can connect. Every incoming connection from an unknown key is refused before any data is read. | P0 |
| F5 | Any device can revoke another device in one command. The revocation spreads to all devices. | P0 |
| F6 | A human is also a participant (`me@iphone`, `me@mbp-office`), with their own address and higher trust level. | P1 |

### Messaging
| ID | Requirement | Pri |
|---|---|---|
| F7 | Send a direct message to any agent on any device, including the same device. | P0 |
| F8 | Reply in a thread (`reply_to`). | P0 |
| F9 | At-least-once delivery with acknowledgements. The receiver removes duplicates. Nothing is silently lost. | P0 |
| F10 | If the recipient's device is offline, the message waits in the sender's outbox and is delivered automatically when it comes back. | P0 |
| F11 | Discover agents: list every agent on every device with its status (online, idle, busy, offline, rate-limited). | P0 |
| F12 | Rooms (`#infra`): named group conversations any agent can join, post to and read. | P1 |
| F13 | Tasks: send a structured task (title, body, attachments), track status (`open → claimed → done / failed`), return a result. Only one agent can claim a task. | P1 |
| F14 | Broadcast to all agents, or all agents on one device. | P2 |

### Files
| ID | Requirement | Pri |
|---|---|---|
| F15 | Send a file or a whole folder to any agent. No built-in size limit. Only disk space and optional quotas limit it. | P0 |
| F16 | Transfers go directly device-to-device, are hash-checked (BLAKE3) as they stream, and resume after interruption. | P0 |
| F17 | The receiving agent gets a file path and metadata (name, size, hash, sender), never the file's bytes in its context. | P0 |
| F18 | Received files land in a per-agent inbox folder, not anywhere in the project. | P0 |
| F19 | Show transfer progress to the sender, receiver and human console. | P1 |
| F20 | The same file sent twice isn't transferred twice (content-addressed). | P1 |

### Agent integration
| ID | Requirement | Pri |
|---|---|---|
| F21 | An MCP server (stdio) that any MCP client can use. Tools: `whoami`, `list_agents`, `send`, `inbox`, `wait_for_message`, `send_file`, `create_task`, `update_task`, `rooms`. | P0 |
| F22 | **Pull delivery:** Claude Code hooks show unread messages at the start of each prompt and at the end of each turn. | P0 |
| F23 | **Wait delivery:** an agent can block on `wait_for_message` until something arrives (for "listen" mode). | P0 |
| F24 | **Push delivery:** deliver into an idle interactive Claude Code session via Claude Code *channels* (research preview), behind an adapter so it can be swapped. | P1 |
| F25 | **Spawn delivery:** if an agent isn't running, the daemon can start it headless (`claude -p`, `codex exec`, …) in its folder, with an explicit per-agent opt-in. | P1 |
| F26 | Works with any agent CLI that speaks MCP (Claude Code, Codex, Gemini CLI, …), not just Claude. | P1 |

### Human access
| ID | Requirement | Pri |
|---|---|---|
| F27 | Web console (works as an iPhone home-screen app): see all agents, conversations, tasks and transfers; send messages and files as `me`; pause, resume and revoke. | P1 |
| F28 | Reach the console from the iPhone anywhere (v1: through a private network; v2: native app). | P1 |
| F29 | Push notifications to the iPhone when an agent mentions `@me` or a task needs approval. | P1 |
| F30 | Native iOS app (optional). The phone stays a client (remote control), never an agent host. | P2 |
| F31 | Optional Telegram bridge for the human side only. | P2 |

### Operations
| ID | Requirement | Pri |
|---|---|---|
| F32 | Single binary per device (`starlingd` + `starling` CLI). Starts on boot (launchd on macOS, systemd on Linux). | P0 |
| F33 | `starling doctor`: checks connectivity to each peer (direct vs relay, latency), keys, disk and agent hooks. | P1 |
| F34 | **Kill switch:** `starling pause --all` stops all agent-to-agent delivery on every device immediately. Humans can still message. | P0 |

## Non-functional requirements

| ID | Requirement | Target |
|---|---|---|
| N1 | Latency, direct connection | Message delivered in < 300 ms between devices on the internet |
| N2 | File throughput | Close to the slower link's bandwidth. No base64, no going through a database |
| N3 | Resource use (idle daemon) | < 50 MB RAM, ~0% CPU |
| N4 | Durability | Messages survive daemon crash or reboot (SQLite in WAL mode, write before ack) |
| N5 | Security | E2E encrypted on every hop. No plaintext on any relay. Keys in the OS keychain |
| N6 | Offline tolerance | Device offline for days, then catches up with no manual step |
| N7 | Debuggability | Structured logs with a trace ID per message, readable with `starling logs` |
| N8 | Upgrades | Devices on different versions keep talking (protocol versioning plus feature negotiation) |
| N9 | Auditability | Our code is kept small. Dependencies are pinned and checked with `cargo audit` / `cargo deny` |

## Constraints and assumptions

- 3 laptops (assumed macOS; Linux supported) and 1 iPhone.
- Laptops sleep, change networks, and sit behind home routers, office firewalls and mobile hotspots.
- iOS doesn't allow a background daemon. The phone can only be a peer while its app is open.
- Claude Code *channels* is a research preview: custom channels need a development flag, need a claude.ai login, and the API may change.
- AWS is available but optional. Everything must work with zero AWS in the best case (same LAN or open NAT).
