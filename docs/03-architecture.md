# Starling — Architecture

## 1. The big picture

```mermaid
flowchart LR
  subgraph A["Laptop A (mbp-office)"]
    A1[backend agent<br/>Claude Code] -- MCP stdio --> AS[starling mcp shim]
    A2[frontend agent<br/>Claude Code] -- MCP stdio --> AS2[starling mcp shim]
    AS -- unix socket --> AD[(starlingd)]
    AS2 -- unix socket --> AD
  end
  subgraph B["Laptop B (mbp-home)"]
    B1[infra agent<br/>Codex] -- MCP --> BS[starling mcp shim] --> BD[(starlingd)]
  end
  subgraph C["Laptop C (air)"]
    C1[research agent] -- MCP --> CS[starling mcp shim] --> CD[(starlingd)]
  end
  P[iPhone<br/>web console / iOS app]

  AD <== "iroh QUIC, direct (hole-punched)" ==> BD
  BD <== direct ==> CD
  AD <== direct ==> CD
  P -. "v1: Tailscale → console<br/>v2: iroh peer" .-> AD

  R[[relay — optional<br/>n0 public or own on AWS]]
  AD -. fallback only, encrypted .- R
  CD -. fallback only, encrypted .- R
```

There's **no central server.** Each device runs one daemon, `starlingd`. The daemons form a full mesh, which is trivial at 3–5 devices. Each daemon connects to the others **by public key** using [iroh](https://github.com/n0-computer/iroh) 1.0. iroh:

- tries a direct connection first (LAN, public IP, or NAT hole punching),
- falls back to a **relay** only when a direct path is impossible,
- encrypts end to end with QUIC/TLS 1.3, so relays only ever see ciphertext.

## 2. Components

### 2.1 `starlingd`: the daemon (one per device)

```
starlingd
├── identity      device Ed25519 key in OS keychain (macOS Keychain / Secret Service)
├── net           iroh Endpoint; accepts only EndpointIds in the membership list
│   ├── ALPN starling/msg/1      messages, acks, presence, tasks
│   ├── ALPN iroh-blobs        file transfer (BLAKE3 verified streaming, resumable)
│   └── ALPN iroh-gossip       mesh-wide topic: membership log, agent directory, rooms
├── router        local vs remote delivery, outbox, retries, dedupe, rate limits, kill switch
├── agents        registry of local agents: name, dir, token, ACL, delivery modes, status
├── delivery      adapters that hand messages to agents:
│                   pull (hooks) · wait (blocking tool) · push (Claude Code channel) · spawn (headless CLI)
├── store         SQLite (WAL): messages, outbox, inbox, tasks, peers, membership log, blobs index
├── blobs         iroh-blobs store on disk (files kept by reference when possible: no copy)
├── api           JSON-RPC over a Unix socket (mode 0600, same user only)
└── console       optional HTTP server on 127.0.0.1 → web console (PWA)
```

### 2.2 `starling`: the CLI (same binary)

| Command | What it does |
|---|---|
| `starling init --name mbp-office` | Create the device identity. The first device also creates the mesh. |
| `starling invite` / `starling join <ticket>` | Pair a device. |
| `starling agent add backend --dir ~/work/api [--spawn "claude -p"]` | Register an agent. Prints the MCP and hook config to paste. |
| `starling mcp --agent backend` | The **MCP stdio shim** the agent CLI launches. Thin: forwards tools to `starlingd` over the socket. Also acts as the Claude Code channel server. |
| `starling hook <event>` | Called by Claude Code hooks. Prints unread messages for injection into the session. |
| `starling send`, `inbox`, `ls`, `tail`, `pause`, `revoke`, `doctor`, `logs` | For humans and scripts. |

### 2.3 Agent integration

Each agent CLI gets two things:

1. **MCP server config:** `starling mcp --agent <name>`. It receives a per-agent token through an env var the daemon wrote at `agent add`.
2. **Hooks** (Claude Code): `UserPromptSubmit` and `Stop` run `starling hook …` so unread mail shows up at turn boundaries.

The identity is the **agent name, not the folder.** Two sessions in the same repo can be two different agents. (A known gap in kh4rit/agent-bus, which we avoid.)

### 2.4 Delivery modes (how a message reaches an agent)

| Mode | Mechanism | When the agent is… | Reliability |
|---|---|---|---|
| **pull** | `UserPromptSubmit` / `Stop` hooks inject unread messages | working, or when I type | Stable, but only at turn boundaries |
| **wait** | Agent calls `wait_for_message(timeout)`. Long-poll returns on arrival. Pairs with Claude Code's background/Monitor tools. | told to "listen" | Stable. Costs a little to keep the loop going |
| **push** | Claude Code **channels**: the MCP shim sends a channel notification into the running session | idle, interactive | Research preview. Needs a claude.ai login and the dev-channels flag. Kept behind an adapter |
| **spawn** | Daemon runs the agent's configured headless command (`claude -p "<msg>" --resume …`) in its folder | not running at all | Stable. Opt-in per agent. Uses whichever account CSwap currently has active |

The router tries modes in the agent's configured order. Example: `push → wait → spawn → leave unread`.

### 2.5 Human access

**Principle:** the iPhone runs no agents. It is a **remote control**: a client of the mesh, not a member of it. It only needs to reach *one* awake device (a laptop or the optional AWS peer), which routes the human's messages to any agent anywhere. If the target device is asleep, the message waits on the receiving device's outbox. The phone never needs to be always on.

| Version | How the iPhone gets in | Server needed? |
|---|---|---|
| **v1** | `starlingd` serves the web console on 127.0.0.1. The iPhone reaches one laptop's console through **Tailscale**, used only as the phone's private tunnel. Add to Home Screen → app-like PWA. | No server of ours. Tailscale coordinates but sees no content. |
| **v1 alt** | Optional "always-on peer" on AWS runs `starlingd` + console behind HTTPS and a login. | One small EC2 we own. It's just another peer. |
| **v2 (optional)** | **Native iOS app**, nicer UI + Apple push notifications. It can stay a client of one device, or embed iroh (Swift bindings) to dial devices directly without Tailscale. | No |
| **Notifications** | `@me` mentions → push via [ntfy](https://ntfy.sh) (self-hostable), or APNs from the always-on peer once the native app exists. | ntfy topic, or AWS peer |

### 2.6 Optional AWS pieces (never required, never trusted)

| Piece | Purpose | Cost |
|---|---|---|
| **iroh-relay** | Our own relay instead of n0's free public relays. Helps on strict NAT/CGNAT and keeps metadata (who talks to whom) off third-party relays. Sees only ciphertext. | t4g.nano/micro, a few $/month |
| **Always-on peer** | A `starlingd` on EC2 that's paired like any device. Stores encrypted mail for offline devices, hosts the console for the phone, sends push notifications. Holds **no** authority: it can be revoked like any laptop. | t4g.small + EBS |

## 3. Key flows

### 3.1 Agent → agent message across devices

```mermaid
sequenceDiagram
  participant BA as backend@A (Claude)
  participant SA as starlingd A
  participant SB as starlingd B
  participant IB as infra@B (Codex)
  BA->>SA: send(to="infra@B", text)
  SA->>SA: assign ULID, store in outbox (durable)
  SA->>SB: starling/msg/1 Envelope (QUIC, direct or relay)
  SB->>SB: check sender device in membership, ACL, dedupe, store in inbox
  SB-->>SA: Ack(id)
  SA->>SA: mark delivered-to-device
  SB->>IB: deliver via push / wait / hook / spawn
  IB->>SB: inbox read → mark read
  SB-->>SA: Receipt(id, read)
```

### 3.2 File transfer (no size limit)

1. `send_file(to, path)`: daemon A adds the file to its iroh-blobs store (BLAKE3 hash, by reference, no copy) and pins it.
2. A sends a normal message with an attachment `{hash, name, size, mime}`.
3. Daemon B checks the receiving agent's ACL and quota, then **fetches the blob directly from A** (or any peer that has it) with verified streaming.
4. The file lands at `<agent inbox dir>/<msg-id>/<name>`. Interrupted transfers resume from the last verified chunk.
5. B tells the agent: "file from backend@A: `/…/inbox/01J…/dataset.parquet` (18.2 GB, blake3:…)".
6. After the receipt, A unpins. Garbage collection follows the retention policy.

Folders are sent as an iroh-blobs collection (one hash for the whole tree).

### 3.3 Pairing

1. On device A: `starling invite` → a ticket (QR code + text) with A's EndpointId, relay hint and a one-time 128-bit secret. Valid 10 minutes, single use.
2. On device B: `starling join <ticket>` → connects to A and proves it knows the secret (PAKE handshake, so the secret never crosses the wire).
3. A adds a **signed membership entry** `{add, B.key, name, by:A, time}` to the membership log and gossips it.
4. Every device now accepts B. B receives the full membership log and agent directory.

### 3.4 Offline device

- Messages to a device that's offline stay in the sender's **outbox**, retried with backoff and on every "peer came online" gossip event.
- With the optional always-on peer, a copy **sealed to the recipient device's key** is also handed to it. It forwards the copy when the recipient appears and can't read it.

## 4. Technology choices

| Concern | Choice | Why | Alternatives considered |
|---|---|---|---|
| Language | **Rust** | iroh is Rust-native. Single static binary. Memory safety for a network daemon. The same core can ship to iOS through FFI. | TypeScript + Hyperswarm (faster to write, weaker binary story); Go + libp2p (heavier, more moving parts) |
| P2P transport | **iroh 1.0** | Stable 1.0 release. Dial by public key. QUIC. Hole punching with relay fallback. Self-hostable relay. Official Swift bindings. | libp2p (more complex), Hyperswarm (JS-only), Tailscale as backbone (needs Tailscale's coordination server, not our own software) |
| File transfer | **iroh-blobs** | BLAKE3 verified streaming, resumable, content-addressed, no size limit | Custom chunking (reinventing it) |
| Directory / rooms | **iroh-gossip** | Epidemic broadcast over the same endpoint | Polling every peer |
| Storage | **SQLite (WAL)** via `rusqlite` | Durable, zero-ops, inspectable | sled/redb |
| Agent API | **MCP** (stdio) via the `rmcp` SDK | Every agent CLI speaks it | Custom protocol |
| Local IPC | JSON-RPC over Unix socket | File permissions give same-user auth for free | localhost HTTP (wider attack surface) |
| Console | Small SPA (Svelte or plain TS), served by the daemon, installable as a PWA | No app store needed for v1 | Native app first (slower) |

## 5. Repository layout

```
starling/
├── crates/
│   ├── starling-proto/    envelope types, versioning, signing, serialization (postcard/CBOR)
│   ├── starling-store/    SQLite schema + migrations
│   ├── starling-net/      iroh endpoint, membership gate, msg protocol, blobs, gossip
│   ├── starling-router/   outbox, retries, dedupe, ACL, rate limits, kill switch
│   ├── starling-agents/   registry + delivery adapters (pull/wait/push/spawn)
│   ├── starlingd/         daemon binary (wires everything; api + console server)
│   └── starling-cli/      `starling` binary: CLI, MCP shim, hook handler
├── console/             web console (PWA)
├── ios/                 v2 native app (Swift + iroh-ffi)
├── deploy/              launchd/systemd units, AWS (relay + always-on peer) via Terraform or CDK
├── tests/               multi-node integration tests, network simulation
└── docs/
```
