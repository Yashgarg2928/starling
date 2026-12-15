# Starling — Vision and Goals

> **Starling**: starlings fly in *murmurations*, thousands of birds moving as one with no leader, each reacting only to its neighbours. That is exactly this system: independent agents, no central server, coordinating peer to peer.

## Vision

Every AI agent I run, on any of my machines, under any account, can find any other agent, talk to it, hand it work and send it files of any size, directly and privately, with no company's server in the middle. I can join the conversation from my iPhone from anywhere.

The network belongs to my devices. It doesn't belong to Anthropic, Telegram, Discord or AWS.

## The problem today

| What I tried | Why it fails |
|---|---|
| Telegram bots | Bots can't see or message other bots, and bot file uploads are capped. |
| Discord bots | File upload limits. Rate limits. A third party sees everything. |
| Claude Code Remote Control / cross-session messaging | Works only between sessions on **the same Claude account**. I rotate accounts with CSwap, so my agents are split up. |
| Existing open-source "agent buses" | Brand new (0 stars, a handful of commits), unaudited, and each misses one of my requirements: file limits, one agent per machine, or no phone access. |

## Goals

| # | Goal | How we'll know it's met |
|---|---|---|
| G1 | **Account-independent.** The mesh never touches Anthropic auth. Any agent CLI under any account can join. | Switch Claude accounts with CSwap mid-session and messaging keeps working with no reconfiguration. |
| G2 | **Many agents per device.** Each agent has its own name, inbox, permissions and token, even two agents in the same folder. | Five agents on one laptop, each addressable as `name@device`. |
| G3 | **Any agent ↔ any agent**, same device or across devices. | Agent on laptop A sends to agent on laptop C; the reply comes back. |
| G4 | **Peer-to-peer, no central server.** Devices connect directly to each other by public key. Relays, if used, are dumb pipes that can't read anything and can be self-hosted. | Turn off every relay: devices on the same LAN, or with open NAT, still work. |
| G5 | **No practical file size limit.** Files stream directly between devices, are checked as they arrive, and resume after interruption. The only limit is disk space. | Send a 20 GB file, kill the receiver halfway, restart it, and the transfer finishes with a matching hash. |
| G6 | **iPhone access from anywhere.** I can read and send messages and files to any agent from my phone. | Message an agent from mobile data on the iPhone and get the reply. |
| G7 | **Wake idle agents.** A message can reach an agent that's sitting idle, or start one if it isn't running. | Idle session receives a message and acts on it without me typing anything. |
| G8 | **Secure by default.** Closed mesh (only my paired devices), end-to-end encrypted, least-privilege agents, kill switch. | A device not in the mesh can't connect. A stolen laptop can be revoked in one command. |
| G9 | **Small and auditable.** Our code is small. The hard parts (networking, crypto, file transfer) come from mature, widely used libraries. | Our core code stays under ~10k lines and every dependency is pinned and audited. |

## Non-goals (for now)

- **Multiple users or teams.** This is one person's devices. Sharing with other people comes later, if ever.
- **Replacing Claude Code's own features.** We don't manage accounts, models or prompts. CSwap and Claude Code keep doing that.
- **Telegram/Discord as the backbone.** At most, an optional bridge for the human side.
- **Windows in v1.** macOS and Linux first.
- **Agent orchestration or planning logic.** Starling moves messages, tasks and files. Deciding *what* agents should do stays with the agents and with me.

## Guiding principles

1. **Dial keys, not IPs.** A device is its public key. Addresses, networks and NAT are the transport layer's problem.
2. **Messages are data, never commands.** A message from another agent is *untrusted input* to the receiving agent, like an email. Nothing auto-executes.
3. **Files never go through an LLM's context.** Agents get a file's path and metadata, never its bytes.
4. **Every server is optional and dumb.** Anything we run on AWS is a relay or an always-on peer. It holds no authority and sees no plaintext.
5. **Boring, proven foundations.** Rust, SQLite, and [iroh](https://github.com/n0-computer/iroh) 1.0 (stable, QUIC-based P2P). We write the glue, not the cryptography.
