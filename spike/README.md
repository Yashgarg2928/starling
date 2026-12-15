# Starling Phase 0 spike

This is a throwaway test program. It checks the riskiest part of the design on *your* networks:

1. Two laptops find each other **by public key only** (no IPs, no port forwarding).
2. Messages go both ways, and you can see whether the path is **DIRECT** or **RELAY**.
3. A big file transfers peer to peer, hash-verified, and **resumes** after Ctrl-C or a crash.

It has no auth and no membership checks, so anyone with your node ID can message it or fetch the files you share. Use test files only.

## Get it onto each laptop

**Option A: build on each laptop (works on any Mac)**
```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
```
```bash
source "$HOME/.cargo/env" && cd spike && cargo build --release
```
The binary ends up at `spike/target/release/starling-spike`.

**Option B: copy the binary.** Only works if the other laptop is also an Apple Silicon Mac (M1/M2/M3/M4...). Copy `target/release/starling-spike` over (AirDrop, USB). macOS may block it because it's unsigned. If so, right-click it in Finder → Open, once.

## Run the tests

On **laptop A** (sharing a test file):
```bash
mkfile -n 10g ~/test10g.bin
```
```bash
./starling-spike up --share ~/test10g.bin
```
It prints its **node id** and a ready-made `get` command. Send both to laptop B (Notes, WhatsApp, anything).

On **laptop B**:
```bash
./starling-spike ping <A_NODE_ID>
```
```bash
./starling-spike up --peer <A_NODE_ID>
```
Type messages and they appear on A. Type `/paths` to see the connection paths. A line like `~ path ... is now DIRECT` means hole punching worked.

File + resume test on B (press Ctrl-C partway through, then run the same command again):
```bash
./starling-spike get <A_NODE_ID> <HASH> ~/received.bin
```

Pure P2P test, no relay at all (add `--no-relay` on **both** laptops):
```bash
./starling-spike --no-relay up --share ~/test10g.bin
```
```bash
./starling-spike --no-relay ping <A_NODE_ID>
```

Two nodes on one laptop: give each its own folder with `--data /tmp/a` and `--data /tmp/b`.

## Test matrix (fill this in)

| # | Laptop A network | Laptop B network | Relay? | Connected? | Final path | RTT | 10 GB speed | Resume OK? |
|---|---|---|---|---|---|---|---|---|
| 1 | Home Wi-Fi | Same home Wi-Fi | default | | | | | |
| 2 | Home Wi-Fi | iPhone hotspot | default | | | | | |
| 3 | Home Wi-Fi | iPhone hotspot | `--no-relay` | | | | | |
| 4 | Office/college Wi-Fi | Home Wi-Fi | default | | | | | |
| 5 | Office/college Wi-Fi | iPhone hotspot | `--no-relay` | | | | | |

**What the results tell us:** if tests 2–5 mostly end up **DIRECT**, true P2P works on your networks and relays are rarely needed. If they stay on **RELAY** or `--no-relay` fails, we move "own relay on AWS" earlier in the plan.

## Results already measured (both nodes on one Mac, Dec 14 2026)

| Test | Result |
|---|---|
| Dial by public key only | ✅ Connected in ~0.6–0.8 s |
| Relay → direct upgrade | ✅ Started via n0 relay (Mumbai, ~115–180 ms), switched to DIRECT (~1 ms) automatically |
| Messages both ways | ✅ |
| 300 MB transfer | ✅ ~70–90 MB/s, SHA-256 identical |
| 3 GB, Ctrl-C at 881 MB, re-run | ✅ Resumed from 881.7 MB, SHA-256 identical |
| 3 GB, `kill -9` at ~850 MB, re-run | ✅ Resumed from 848.6 MB, SHA-256 identical |
| `--no-relay` (pure P2P) | ✅ Direct connection, ~1 ms |

Two findings are already folded into the design:
1. **Crash-safe resume needs a periodic store sync.** Without it, a `kill -9` restarted from 0. Now the program syncs every 2 s.
2. **Pure P2P needs direct IPs published.** By default iroh publishes only the relay address to its lookup service (a privacy choice). In `--no-relay` mode we publish IPs too. Trade-off: anyone who knows your node ID can see your IP addresses.
