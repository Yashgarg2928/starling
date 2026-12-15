# Starling — Implementation Plan

Each phase ends with an **exit test** that has to pass on the real laptops before the next phase starts. Time estimates assume one developer working with Claude Code. They're rough.

## Phase 0: Networking spike (2–3 days) — *prove the risky part first*

**Build:** two throwaway Rust binaries using iroh + iroh-blobs. One listens, one dials by EndpointId. They exchange text messages and a file.

**Exit test:**
- [ ] Laptop A on home Wi-Fi ↔ laptop B on iPhone hotspot: messages both ways.
- [ ] `starling doctor`-style report: was the path direct or relayed? Latency?
- [ ] 10 GB file A → B. Kill B at 50%, restart, and it resumes. The final BLAKE3 hash matches.
- [ ] Repeat on office/college network if available.

**Decision gate:** if direct connections rarely succeed on your networks, plan the own AWS relay earlier (Phase 6 → Phase 2).

## Phase 1: Core daemon (1.5–2 weeks)

**Build:** `starling-proto`, `starling-store`, `starling-net`, `starling-router`, `starlingd`, CLI basics.

- Device identity in the keychain. `starling init`.
- Pairing: `invite` / `join` with PAKE plus approval prompt. Signed membership log over gossip. `revoke`.
- Connection gate (reject non-members at the handshake).
- Envelope, signing, outbox, Ack/Receipt, retries, dedupe, HLC.
- Unix-socket JSON-RPC API. Owner token.
- CLI: `send`, `inbox`, `tail`, `ls`, `pause`, `logs`, `doctor`.
- launchd/systemd service files.

**Exit test:**
- [ ] 3 laptops paired. `starling send me@air "hi"` from each to each works.
- [ ] Turn B off, send 50 messages, turn B on: all 50 arrive once, in order.
- [ ] Revoke C: C can no longer connect. Unpaired device: connection refused.
- [ ] Router property tests (dedupe, ordering, retry) and fuzzed envelope decoder in CI.

## Phase 2: Agents (1–1.5 weeks)

**Build:** `starling-agents`, MCP shim (`starling mcp --agent X`), hooks (`starling hook`).

- `starling agent add/rm/ls/rotate`. Per-agent token and ACL.
- MCP tools: `whoami`, `list_agents`, `describe_self`, `send`, `inbox`, `wait_for_message`.
- Delivery: **pull** (UserPromptSubmit + Stop hooks) and **wait**.
- Provenance wrapping, trust levels, hop cap, rate limits, loop detector, `pause --all`.
- Directory and presence gossip → `list_agents` across devices.
- `starling agent add` prints the exact `.mcp.json` / `claude mcp add` and hooks config.

**Exit test:**
- [ ] 2 Claude Code agents on laptop A + 1 Codex agent on laptop B + 1 Claude agent on C. Each lists the others and holds a 3-way conversation.
- [ ] Two agents in **the same folder** stay separate.
- [ ] Switch Claude accounts with CSwap mid-conversation: nothing breaks.
- [ ] Two agents told to "keep replying forever" get stopped by the loop detector, and I'm notified.

## Phase 3: Files (1 week)

**Build:** iroh-blobs integration, `send_file`, `transfer_status`, inbox folders, quotas, GC, folder sends (collections).

**Exit test:**
- [ ] An agent sends a 20 GB file to an agent on another laptop. The receiving agent gets a path, not bytes.
- [ ] Interrupted transfer resumes.
- [ ] Sending the same file twice → the second one is instant (dedupe).
- [ ] Receiver with insufficient disk rejects cleanly with a reason.

## Phase 4: Human access, iPhone v1 (1–1.5 weeks)

**Build:** web console (PWA) served by `starlingd` on 127.0.0.1. Tailscale for the phone. ntfy notifications.

- Views: agents (status), conversations, rooms, tasks, transfers.
- Send messages and files as `me` (trust = human).
- Controls: pause/resume all, pause an agent, approve `needs_approval` tasks, revoke a device.
- Failover: the console can switch to any laptop's daemon.

**Exit test:**
- [ ] On iPhone mobile data: open the console, message an agent on laptop B, see its reply.
- [ ] Upload a photo/file from the phone to an agent.
- [ ] Get a phone notification when an agent mentions `@me`.

## Phase 5: Wake-ups and autonomy (1 week)

**Build:** **push** adapter (Claude Code channels, behind a flag) and **spawn** adapter (headless CLI per agent, with an allow-list). Tasks (`create/claim/update`) and rooms.

**Exit test:**
- [ ] An idle interactive Claude session receives a message through push and acts on it.
- [ ] A message to a non-running agent spawns it headless. The reply comes back. It exits.
- [ ] A task is claimed by exactly one of two competing agents.
- [ ] Push failure falls back to spawn automatically.

## Phase 6: Optional AWS (3–5 days)

**Build:** Terraform/CDK for (a) our own `iroh-relay`, (b) an always-on `starlingd` peer with a sealed mailbox, console + HTTPS, ntfy/APNs.

**Exit test:**
- [ ] Every laptop configured to use only our relay. Hotspot-to-hotspot still works.
- [ ] A laptop asleep all night gets its messages on wake via the mailbox peer, even if the sender is now offline.
- [ ] Revoking the AWS peer works like revoking any device.

## Phase 7: Native iOS app (2–3 weeks)

**Build:** SwiftUI app embedding iroh via iroh-ffi. The phone is `me@iphone`, a real peer: chat, files (no limit), approvals, APNs notifications.

**Exit test:**
- [ ] Phone ↔ agents with Tailscale uninstalled.
- [ ] Send a 2 GB video from the phone to an agent.

## Phase 8: Hardening (ongoing)

- Security review of the full threat model (security doc). External review if you'll ever share it.
- Chaos tests: packet loss, network flaps, kill -9 mid-write, clock skew.
- `self-update` from signed releases.
- Docs: install guide, agent setup guide, threat model.

## Rough total

| Path | Time |
|---|---|
| Usable MVP: phases 0–3 (laptops, agents, unlimited files) | **~4–5 weeks** |
| Plus phone + wake-ups: phases 4–5 | **~7 weeks** |
| Everything including AWS and native iOS | **~10–12 weeks** |

## Testing strategy

| Layer | How |
|---|---|
| Unit | Envelope encode/decode, signing, HLC, ACL rules |
| Property | Router: any sequence of send/crash/reconnect → each message delivered exactly once to the agent |
| Fuzz | `cargo fuzz` on every decoder that reads network bytes |
| Integration | N in-process daemons on localhost with a simulated lossy network |
| Real-world | The exit tests above, on your 3 laptops + iPhone |
| Security | Threat-model walkthrough per phase. `cargo audit` / `cargo deny` in CI |
