// Starling relay (Cloudflare Worker + Durable Object).
//
// URL layout (same on the Worker and on the Pages site, which forwards here):
//   /m/<mesh>/_relay   a laptop's daemon connects here (WebSocket, Bearer <mesh secret>)
//   /m/<mesh>/...      the console: passed to one of the mesh's connected laptops
//
// The relay stores nothing but a hash of the mesh secret. It can't sign anyone in:
// every request is checked by the laptop (session cookie or token), as on the LAN.
//
// Wire protocol over the WebSocket (JSON text frames):
//   relay -> laptop  {t:"req", id, method, path, query, headers}
//   both ways        {t:"body", id, data:<base64>, last:bool}   (chunks, <=256 KB raw)
//                    {t:"ack", id}                                (one per body chunk)
//   laptop -> relay  {t:"res", id, status, headers}
//                    {t:"err", id, message}
//   "ping" / "pong" keep the connection alive (answered without waking the object).

const MESH_RE = /^\/m\/([0-9a-f]{32})(\/.*)?$/;
const CHUNK = 256 * 1024;
const WINDOW = 8; // unacknowledged chunks in flight per direction
const REQ_HEADERS = ["cookie", "content-type", "x-starling", "authorization", "accept", "range"];
// Laptops ping every 25 s. One that hasn't for this long has lost its connection (Wi-Fi gone,
// lid shut) even if its socket still looks open here: skip it, so phones reach the others.
const STALE_MS = 70 * 1000;
// A laptop that hasn't started answering a request (with no body) after this long is
// treated as gone for that request, and the next laptop is asked instead.
const FIRST_BYTE_MS = 12 * 1000;
const UNSENT = Symbol("unsent");

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const m = url.pathname.match(MESH_RE);
    if (!m) return new Response("Starling relay", { status: 404 });
    return env.MESH.get(env.MESH.idFromName(m[1])).fetch(request);
  },
};

const b64 = (u8) => { let s = ""; for (let i = 0; i < u8.length; i += 0x8000) s += String.fromCharCode(...u8.subarray(i, i + 0x8000)); return btoa(s); };
const unb64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
async function sha256(s) { return b64(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(s)))); }

export class Mesh {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.env = env;
    this.pending = new Map(); // id -> {resolve, reject, writer, acks, waiters}
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  async fetch(request) {
    const url = new URL(request.url);
    const [, mesh, rest = "/"] = url.pathname.match(MESH_RE);
    if (rest === "/_relay") return this.connect(request, url);
    if (url.pathname === `/m/${mesh}`) return Response.redirect(`${url.origin}/m/${mesh}/`, 301);
    return this.forward(request, rest, url.search);
  }

  // ---------- laptops ----------
  async connect(request, url) {
    if (request.headers.get("Upgrade") !== "websocket") return new Response("expected a WebSocket", { status: 426 });
    const secret = (request.headers.get("Authorization") || "").replace(/^Bearer /, "");
    const device = (url.searchParams.get("device") || "").slice(0, 60);
    // Console revision this laptop serves (older laptops send none = 0).
    const rev = parseInt(url.searchParams.get("rev") || "0", 10) || 0;
    if (secret.length < 32 || !device) return new Response("missing secret or device", { status: 401 });
    const h = await sha256(secret);
    const known = await this.ctx.storage.get("secret");
    if (!known) await this.ctx.storage.put("secret", h); // first laptop claims this mesh id
    else if (known !== h) return new Response("wrong mesh secret", { status: 403 });
    // One socket per device: a reconnect replaces the old one.
    for (const ws of this.ctx.getWebSockets(device)) { try { ws.close(1000, "replaced"); } catch {} }
    const pair = new WebSocketPair();
    this.ctx.acceptWebSocket(pair[1], [device]);
    pair[1].serializeAttachment({ device, rev, at: Date.now() });
    return new Response(null, { status: 101, webSocket: pair[0] });
  }

  // The laptops that are really there: newest console first, then most recently connected.
  laptops() {
    const now = Date.now(), stale = Number(this.env.STALE_MS) || STALE_MS;
    const live = [];
    for (const ws of this.ctx.getWebSockets()) {
      const a = ws.deserializeAttachment() || {};
      let seen = a.at || 0;
      try { const t = this.ctx.getWebSocketAutoResponseTimestamp(ws); if (t) seen = Math.max(seen, t.getTime()); } catch {}
      if (a.seen) seen = Math.max(seen, a.seen);
      if (now - seen < stale) live.push({ ws, ...a, seen });
      else { try { ws.close(1011, "no ping"); } catch {} } // it reconnects if it's still there
    }
    return live.sort((a, b) => (b.rev || 0) - (a.rev || 0) || b.at - a.at);
  }

  webSocketMessage(ws, raw) {
    if (typeof raw !== "string") return;
    try { const a = ws.deserializeAttachment() || {}; if (Date.now() - (a.seen || 0) > 10000) ws.serializeAttachment({ ...a, seen: Date.now() }); } catch {}
    let f; try { f = JSON.parse(raw); } catch { return; }
    const p = this.pending.get(f.id);
    if (!p) return;
    if (f.t === "res") {
      const { readable, writable } = new TransformStream();
      p.writer = writable.getWriter();
      const headers = new Headers();
      for (const [k, v] of f.headers || []) headers.append(k, v);
      headers.set("cache-control", headers.get("cache-control") || "no-store");
      const nobody = f.status === 204 || f.status === 304 || f.status === 101;
      p.resolve(new Response(nobody ? null : readable, { status: f.status, headers }));
      if (nobody) { p.writer.close().catch(() => {}); this.pending.delete(f.id); }
    } else if (f.t === "body" && p.writer) {
      const w = p.writer;
      const data = f.data ? unb64(f.data) : null;
      (async () => {
        try {
          if (data && data.length) await w.write(data);
          if (f.last) { await w.close(); this.pending.delete(f.id); }
          ws.send(JSON.stringify({ t: "ack", id: f.id }));
        } catch { this.pending.delete(f.id); ws.send(JSON.stringify({ t: "cancel", id: f.id })); }
      })();
    } else if (f.t === "ack") {
      p.acks++;
      const w = p.waiters.shift(); if (w) w();
    } else if (f.t === "err") {
      p.reject(new Error(f.message || "laptop error"));
      this.pending.delete(f.id);
    }
  }

  webSocketClose(ws) { try { ws.close(); } catch {} }
  webSocketError() {}

  // ---------- phones ----------
  async forward(request, path, query) {
    const all = this.laptops();
    const api = path.startsWith("/api/");
    if (!all.length) return page(503, "None of your laptops is online", "Starling runs on your laptops. Open one (and make sure Starling is running), then reload this page.", api);
    // The laptop this phone signed in to: a header from the page's own requests, or the
    // starling_dev cookie, which browsers also send for <img>/<video>/<audio> and page loads.
    const cookieDev = ((request.headers.get("cookie") || "").match(/(?:^|;\s*)starling_dev=([\w.-]+)/) || [])[1];
    const want = request.headers.get("x-starling-device") || cookieDev;
    // The page itself (HTML, service worker, icons) needs no sign-in: always serve the newest
    // console, so a phone tied to a laptop that hasn't updated yet still gets the new screen.
    // API calls go to the laptop the phone picked; sign-ins are shared by every laptop, so
    // when that one is gone, any other can answer.
    const first = (api && all.find((l) => l.device === want)) || all[0];
    const order = [first, ...all.filter((l) => l !== first)];
    // A request without a body is safe to ask again elsewhere; one with a body (a message,
    // a file) is sent once, so it can never arrive twice.
    const retry = !request.body;
    for (let i = 0; i < order.length; i++) {
      const last = !retry || i === order.length - 1;
      const r = await this.ask(order[i].ws, request, path, query, last ? 120000 : Number(this.env.FIRST_BYTE_MS) || FIRST_BYTE_MS);
      if (r === UNSENT) continue; // that laptop's connection is gone: nothing reached it
      if (r) return r;
      if (!retry) break;
    }
    return page(502, "Your laptop didn't answer", "It may be asleep or its connection dropped. Try again in a moment.", api);
  }

  // Pass one request to one laptop. Resolves to its Response, or null if it didn't start
  // answering within `wait` ms (or its connection is gone).
  async ask(ws, request, path, query, wait) {
    const id = crypto.randomUUID();
    const headers = [];
    for (const k of REQ_HEADERS) { const v = request.headers.get(k); if (v) headers.push([k, v]); }
    let sent = 0;
    const p = { acks: 0, waiters: [], writer: null };
    const response = new Promise((resolve, reject) => { p.resolve = resolve; p.reject = reject; });
    this.pending.set(id, p);
    const send = (o) => ws.send(JSON.stringify(o));
    let timer;
    try {
      send({ t: "req", id, method: request.method, path, query: query.replace(/^\?/, ""), headers });
    } catch {
      this.pending.delete(id);
      return UNSENT;
    }
    try {
      // Request body, chunked, at most WINDOW chunks ahead of the laptop's acks.
      if (request.body) {
        const reader = request.body.getReader();
        let buf = new Uint8Array(0);
        const flush = async (last) => {
          while (sent - p.acks >= WINDOW) await new Promise((r) => p.waiters.push(r));
          send({ t: "body", id, data: b64(buf), last }); sent++; buf = new Uint8Array(0);
        };
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          const n = new Uint8Array(buf.length + value.length); n.set(buf); n.set(value, buf.length); buf = n;
          while (buf.length >= CHUNK) { const rest = buf.slice(CHUNK); buf = buf.slice(0, CHUNK); await flush(false); buf = rest; }
        }
        await flush(true);
      } else {
        send({ t: "body", id, data: "", last: true });
      }
      const timeout = new Promise((_, rej) => { timer = setTimeout(() => rej(new Error("timeout")), wait); });
      return await Promise.race([response, timeout]);
    } catch (e) {
      this.pending.delete(id);
      try { send({ t: "cancel", id }); } catch {}
      return null;
    } finally {
      clearTimeout(timer);
    }
  }
}

function page(status, title, text, plain) {
  if (plain) return new Response(`${title}. ${text}`, { status, headers: { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store" } });
  const html = `<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><title>${title}</title>
<body style="margin:0;background:#0b0d12;color:#e9ecf2;font:16px/1.5 -apple-system,system-ui,sans-serif;display:grid;place-items:center;min-height:100vh;padding:24px;box-sizing:border-box">
<div style="max-width:360px"><h1 style="font-size:22px">${title}</h1><p style="color:#8a92a6">${text}</p>
<button onclick="location.reload()" style="font:inherit;font-weight:600;border:0;border-radius:12px;padding:12px 18px;background:#e9ecf2;color:#0b0d12">Reload</button></div>`;
  return new Response(html, { status, headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" } });
}
