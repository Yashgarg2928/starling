# Starling phone relay (Cloudflare)

Lets phones reach the Starling console from anywhere, with nothing to install and no Tailscale.

```
phone ──HTTPS──> <your-relay>.pages.dev/m/<mesh>/...  (Pages Function)
                          │
                          ▼
                 Durable Object "Mesh" (worker starling-relay), one per mesh
                          ▲
laptop daemons ──WebSocket── /m/<mesh>/_relay   (each laptop keeps one open)
```

- A phone request is passed to one connected laptop (the one named in `X-Starling-Device`, else the one with the newest console). The laptop answers it with its own console, so sign-in and permissions are checked on the laptop, as on the LAN. Sign-ins are shared by every laptop, so any of them can answer.
- Phones never depend on one laptop. Laptops ping the relay every 25 s; one that hasn't for 70 s (Wi-Fi gone, lid shut, even if its connection still looks open) is skipped. A request without a body that a laptop doesn't start answering within 12 s is asked of the next laptop. A message or file is sent to one laptop only, so it can never arrive twice.
- The relay stores only a SHA-256 of the mesh secret. The first laptop to connect with a given mesh id claims it.
- Bodies are streamed in 256 KB chunks with acknowledgements, so large files work in both directions.
- Idle laptops cost nothing: the Durable Object uses WebSocket hibernation, and keep-alive pings are answered without waking it.

Starling has no built-in relay address. Each team deploys its own (below, about 5 minutes on the free plan) and sets it once; the address is then shared with every laptop in the mesh, including laptops that join later.

This is only for phones. Laptops talk to each other directly, peer to peer (iroh), using n0's public relays as a fallback when a direct path isn't possible. Running your own iroh relay needs a server with UDP (for example a small VPS); it can't run on Cloudflare.

## Deploy your own

Needs Node.js 22 or newer and a Cloudflare account (the free plan is enough).

```bash
cd relay/worker
npx wrangler login
npx wrangler deploy            # the Durable Object (worker "starling-relay")
cd ../pages
npx wrangler pages project create <your-name> --production-branch main
npx wrangler pages deploy --branch main
```

If the worker deploy says you need a workers.dev subdomain, open Workers in the Cloudflare dashboard once (it creates one), then deploy again.

Set `name` in `pages/wrangler.toml` to your Pages project name. Then point Starling at it, on any one laptop:

```bash
starling relay https://<your-name>.pages.dev
```

The setting is shared with every laptop in the mesh.

## Test locally

```bash
cd relay/worker && npx wrangler dev --port 8787
starling relay http://127.0.0.1:8787     # on a test laptop
```

Then open the phone link it prints.

To test that phones fail over between laptops (two simulated laptops, one goes silent):

```bash
cd relay/worker && npx wrangler dev --port 8787 --var STALE_MS:4000 --var FIRST_BYTE_MS:2000
node test/failover.mjs     # in another terminal
```
