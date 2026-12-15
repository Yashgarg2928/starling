# Starling — Problems and Solutions Register

Every known hard problem, how bad it is, and what we do about it. Severity: 🔴 could sink the project · 🟠 painful · 🟡 annoying.

## A. Networking / peer-to-peer

| # | Problem | Sev | Solution |
|---|---|---|---|
| A1 | **"Pure P2P with zero servers" isn't fully possible.** Two devices behind strict NAT (symmetric NAT, mobile CGNAT, some office firewalls) can't hole-punch, and any first contact needs a rendezvous point. | 🔴 | Be honest about it: **direct P2P whenever possible, encrypted relay only as fallback.** Default to n0's free public relays (they see only ciphertext). Later run our own `iroh-relay` on AWS so no third party is involved. Track the direct-vs-relayed ratio with `starling doctor`. |
| A2 | Laptops change networks (home → café → hotspot). | 🟠 | iroh handles path migration and re-hole-punching. The router retries on reconnect. Messages stay safe in the outbox meanwhile. |
| A3b | **Phase 0 finding:** by default iroh publishes only the relay address to the public lookup service, which hides your IP. Pure no-relay mode works only if direct IPs are published (verified), and then anyone who knows a device ID can see its IPs. | 🟡 | Default: relay-only publishing (private). Pure-P2P mode is an explicit opt-in. Same-LAN devices can use local discovery (mDNS) instead. |
| A3 | Finding peers after a network change. | 🟡 | Devices dial each other **by key**. iroh resolves the current address through the relay/discovery service. Local discovery on the same LAN as well. |
| A4 | Device asleep or off → nobody can deliver to it. | 🟠 | Sender outbox with retries (v1). Optional always-on peer on AWS holds sealed copies (v2). macOS: offer `pmset` / "prevent sleep on power adapter" guidance for "server" laptops. |
| A5 | Full mesh doesn't scale. | 🟡 | Irrelevant at 3–10 devices. Gossip already handles the directory. Revisit past ~50. |

## B. Agent integration (Claude Code)

| # | Problem | Sev | Solution |
|---|---|---|---|
| B1 | **An idle Claude Code session doesn't wake up on its own.** MCP tools only run when the model calls them. | 🔴 | Four delivery modes with fallbacks (architecture §2.4): **push** via channels, **wait** via a blocking tool, **pull** via hooks, **spawn** a headless run. Every agent always has at least pull + spawn. |
| B2 | Claude Code **channels** is a research preview: custom channels need a dev flag, need a claude.ai login, and the contract may change. | 🟠 | Isolate it in one adapter. Never depend on it alone. Fall back to wait/spawn automatically if the push isn't acknowledged within N seconds. |
| B3 | Two sessions in the same folder get confused about identity. | 🟡 | Identity = agent name + token, set in the MCP config per session (`starling mcp --agent reviewer`), not derived from the folder. |
| B4 | **CSwap rotates accounts.** An agent may hit a rate limit or switch accounts mid-conversation. | 🟡 | The mesh is account-blind, so nothing breaks. If a spawn fails with a usage-limit error, mark the agent `rate_limited`, keep its messages queued, retry later, and notify me. |
| B5 | Messages bloat the agent's context and burn tokens. | 🟠 | Body cap of 64 KiB. Files never inline. The inbox shows summaries plus "N more unread". Agents fetch full threads on demand. |
| B6 | Different CLIs (Claude Code, Codex, Gemini) have different hooks/wake mechanisms. | 🟡 | MCP tools are the common floor. Hooks and push are per-CLI adapters. Spawn command is configurable per agent. |

## C. Files

| # | Problem | Sev | Solution |
|---|---|---|---|
| C1 | "No limit" vs disk space. A 200 GB send can fill the receiver. | 🟠 | Check free space before accepting. Per-agent and per-device quotas (default: no cap, warn when < 10% disk free). The receiver can reject with a reason. |
| C2 | Interrupted transfers. | 🟡 | iroh-blobs resumes from verified chunks. **Phase 0 finding:** after a hard crash it only resumes if the store's metadata was synced, so the daemon must call `sync_db()` every few seconds during downloads (verified: `kill -9` at 848 MB of 3 GB resumed correctly). |
| C3 | Sender deletes or edits the file before the receiver fetches it. | 🟡 | Snapshot on send: import into the blob store (copy-on-write where the filesystem supports it). The hash is fixed at send time, and a mismatch is detected. |
| C4 | Malicious or huge archives. | 🟠 | Quarantine inbox. Never auto-extract. Agents decide what to open. |
| C5 | Storage piles up. | 🟡 | GC: unpin once receipts arrive. Retention policy (e.g. 7 days for the sender's copies). `starling gc`. |

## D. Phone (iPhone)

| # | Problem | Sev | Solution |
|---|---|---|---|
| D1 | **iOS won't run a background daemon.** The phone can't be an always-on peer. | 🟠 | The phone is a *client of the mesh* through a laptop's console (v1, over Tailscale), or a *foreground peer* via a native app (v2). It never has to be online for agents to work. |
| D2 | A browser can't speak iroh/QUIC directly. | 🟡 | v1 goes through the daemon's HTTP console. v2 native app uses iroh-ffi Swift bindings. |
| D3 | Push notifications need Apple's servers (APNs) plus a sender. | 🟡 | v1: ntfy topic (self-hosted on AWS or ntfy.sh). v2: APNs sent from the AWS always-on peer. |
| D4 | If the laptop serving the console is asleep, the phone loses access. | 🟠 | Phone app/console can point at any laptop (failover list). Or use the always-on AWS peer as the phone's entry point. |
| D5 | User dislikes depending on Tailscale. | 🟡 | Tailscale is only a v1 shortcut for the phone. v2 native app removes it. Headscale on AWS is a self-hosted middle option. |

## E. Safety and security

| # | Problem | Sev | Solution |
|---|---|---|---|
| E1 | **Agent-to-agent prompt injection.** | 🔴 | Defence in depth: provenance wrapping, trust levels, ACLs, permission modes kept on, rate limits, kill switch, approval tasks, audit log (security doc §3). |
| E2 | **Runaway loops** burning every account's usage. | 🔴 | Hop cap, rate limits, per-thread budgets, loop detector, `pause --all`, phone notification on trip. |
| E3 | Stolen laptop. | 🟠 | Revoke command, keychain keys, FileVault. |
| E4 | Our own code has bugs. Your concern about 0-star repos applies to us too. | 🟠 | Keep it small. Reuse audited libraries for the hard parts. Fuzzing plus property and integration tests. Threat-model review per phase. Run it yourself for weeks before trusting it with anything sensitive. |
| E5 | Secrets leaking through messages or files. | 🟠 | Data is encrypted at rest only if the disk is (FileVault). Optional per-message "sensitive" flag that is never stored on the mailbox peer. Never log message bodies at info level. |

## F. Reliability and operations

| # | Problem | Sev | Solution |
|---|---|---|---|
| F1 | Duplicate or out-of-order messages. | 🟡 | ULID dedupe, HLC ordering per thread. |
| F2 | Clock skew between laptops. | 🟡 | Hybrid logical clocks. No reliance on wall time for ordering. |
| F3 | Devices on different versions. | 🟡 | ALPN versioning + feature negotiation. Unknown kinds are stored and ignored. |
| F4 | Daemon crash or OS reboot. | 🟡 | launchd/systemd keep-alive. SQLite WAL. Write before ack. |
| F5 | Hard to debug a distributed system. | 🟠 | Trace ID per message across devices. `starling logs --trace <id>` gathers logs from peers. `starling doctor`. |
| F6 | Upgrading 3 laptops by hand. | 🟡 | `starling self-update` from signed GitHub releases. Later, the mesh can tell peers "new version available". |

## G. Project risks

| # | Problem | Sev | Solution |
|---|---|---|---|
| G1 | Scope creep (rooms, tasks, iOS app, AWS…) before the basics work. | 🟠 | Strict phases (implementation plan). Phase 0 spike must prove networking + 10 GB file transfer before anything else. |
| G2 | Rust is slower to write than TypeScript. | 🟡 | Worth it for one static binary, safety and iOS reuse. If speed matters more, fall back to TypeScript + Hyperswarm for a prototype. |
| G3 | Claude Code features change (hooks, channels, MCP). | 🟡 | Adapters per integration. Integration tests against the current CLI version. |
| G4 | Terms of service. Running automated agents across several personal accounts. | 🟡 | Outside Starling's scope (CSwap's job), but worth checking the account terms you're on. Starling itself only moves messages. |
