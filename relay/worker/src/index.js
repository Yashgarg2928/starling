// Starling relay (Cloudflare Worker + Durable Object).
//
// URL layout (same on the Worker and on the Pages site, which forwards here):
//   /m/<mesh>/_relay   a laptop's daemon connects here (WebSocket, Bearer <mesh secret>)
//   /m/<mesh>/...      the console: passed to one of the mesh's connected laptops
//
// The relay stores nothing but a hash of the mesh secret. It can't sign anyone in:
// every request is checked by the laptop (session cookie or token), as on the LAN.
//
// Wire protocol over the WebSocket (JSON text frames, plus binary body frames):
//   relay -> laptop  {t:"req", id, method, path, query, headers}
//   both ways        {t:"body", id, data:<base64>, last:bool}   (chunks, <=256 KB raw)
//                    {t:"ack", id}                                (one per body chunk)
//   laptop -> relay  {t:"res", id, status, headers}
//                    {t:"err", id, message}
//   "ping" / "pong" keep the connection alive (answered without waking the object).
// Binary body frames: a laptop that connects with bin=1 gets {t:"hello", bin:1, now} first. From
// then on body chunks both ways may be binary instead: [kind][id length][id][data], kind 1 =
// more to come, 2 = last. No base64: a third fewer bytes and far less work here.
//
// Which laptop answers: every request is acknowledged by the laptop as soon as it arrives
// (the ack of its first body frame). One that doesn't ack within ACK_MS never got it (lid
// shut, Wi-Fi gone), so the request, even a message with a body, goes to the next laptop.
// Once a laptop has it, the relay waits for its answer (a file it first fetches from another
// laptop can take minutes) unless its connection drops.

const MESH_RE = /^\/m\/([0-9a-f]{32})(\/.*)?$/;
const CHUNK = 256 * 1024;
const WINDOW = 16; // unacknowledged chunks in flight per direction
const REQ_HEADERS = ["cookie", "content-type", "x-starling", "authorization", "accept", "range"];
// Laptops ping every 25 s. One that hasn't for this long has lost its connection (Wi-Fi gone,
// lid shut) even if its socket still looks open here: skip it, so phones reach the others.
const STALE_MS = 70 * 1000;
// A live laptop acknowledges a request at once; without an ack by then, ask the next one.
const ACK_MS = 6 * 1000;
// How long a laptop that has the request may take to start answering.
const ANSWER_MS = 5 * 60 * 1000;
const NOACK = Symbol("noack");
const EMPTY = new Uint8Array(0);
const enc = new TextEncoder(), dec = new TextDecoder();

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const m = url.pathname.match(MESH_RE);
    if (!m) return new Response("Starling relay", { status: 404 });
    return env.MESH.get(env.MESH.idFromName(m[1])).fetch(request);
  },
};

const b64 = (u8) => { let s = ""; for (let i = 0; i < u8.length; i += 0x8000) s += String.fromCharCode(...u8.subarray(i, i + 0x8000)); return btoa(s); };
const unb64 = (s) => { const b = atob(s), u = new Uint8Array(b.length); for (let i = 0; i < b.length; i++) u[i] = b.charCodeAt(i); return u; };
async function sha256(s) { return b64(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(s)))); }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// One binary body frame.
function binFrame(id, data, last) {
  const idb = enc.encode(id), f = new Uint8Array(2 + idb.length + data.length);
  f[0] = last ? 2 : 1; f[1] = idb.length; f.set(idb, 2); f.set(data, 2 + idb.length);
  return f;
}

// Up to CHUNK bytes of a request body. `carry` is what the last call read past its chunk.
async function readChunk(reader, carry) {
  const parts = carry.length ? [carry] : [];
  let n = carry.length, done = false;
  while (n < CHUNK) {
    const r = await reader.read();
    if (r.done) { done = true; break; }
    parts.push(r.value); n += r.value.length;
  }
  const all = parts.length === 1 ? parts[0] : new Uint8Array(n);
  if (parts.length !== 1) { let o = 0; for (const p of parts) { all.set(p, o); o += p.length; } }
  if (all.length > CHUNK) return { data: all.subarray(0, CHUNK), carry: all.slice(CHUNK), done: false };
  return { data: all, carry: EMPTY, done };
}

export class Mesh {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.env = env;
    this.pending = new Map(); // id -> {ws, acks, writer, settled, result, wake[]}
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
    const bin = url.searchParams.get("bin") === "1";
    if (secret.length < 32 || !device) return new Response("missing secret or device", { status: 401 });
    const h = await sha256(secret);
    const known = await this.ctx.storage.get("secret");
    if (!known) await this.ctx.storage.put("secret", h); // first laptop claims this mesh id
    else if (known !== h) return new Response("wrong mesh secret", { status: 403 });
    // One socket per device: a reconnect replaces the old one.
    for (const ws of this.ctx.getWebSockets(device)) { try { ws.close(1000, "replaced"); } catch {} }
    const pair = new WebSocketPair();
    this.ctx.acceptWebSocket(pair[1], [device]);
    pair[1].serializeAttachment({ device, rev, bin, at: Date.now() });
    // `now` lets the laptop spot requests that reach it too late (see `at` below).
    if (bin) pair[1].send(JSON.stringify({ t: "hello", bin: 1, now: Date.now(), ack_ms: Number(this.env.ACK_MS) || ACK_MS }));
    return new Response(null, { status: 101, webSocket: pair[0] });
  }

  // When this laptop was last heard from (connected, pinged or sent anything).
  seenAt(ws) {
    const a = ws.deserializeAttachment() || {};
    let seen = Math.max(a.at || 0, a.seen || 0);
    try { const t = this.ctx.getWebSocketAutoResponseTimestamp(ws); if (t) seen = Math.max(seen, t.getTime()); } catch {}
    return seen;
  }

  alive(ws) {
    return ws.readyState === 1 && Date.now() - this.seenAt(ws) < (Number(this.env.STALE_MS) || STALE_MS);
  }

  // The laptops that are really there: newest console first, then most recently connected.
  laptops() {
    const live = [];
    for (const ws of this.ctx.getWebSockets()) {
      if (this.alive(ws)) live.push({ ws, ...(ws.deserializeAttachment() || {}) });
      else { try { ws.close(1011, "no ping"); } catch {} } // it reconnects if it's still there
    }
    return live.sort((a, b) => (b.rev || 0) - (a.rev || 0) || b.at - a.at);
  }

  poke(p) { const w = p.wake; p.wake = []; for (const f of w) f(); }

  // Wait until cond() holds (true) or ms pass (false).
  async until(p, cond, ms) {
    const end = Date.now() + ms;
    while (!cond()) {
      const left = end - Date.now();
      if (left <= 0) return false;
      await new Promise((r) => { p.wake.push(r); setTimeout(r, Math.min(left, 10000)); });
    }
    return true;
  }

  webSocketMessage(ws, raw) {
    try { const a = ws.deserializeAttachment() || {}; if (Date.now() - (a.seen || 0) > 10000) ws.serializeAttachment({ ...a, seen: Date.now() }); } catch {}
    if (typeof raw !== "string") {
      const u = new Uint8Array(raw);
      if (u.length < 2 || (u[0] !== 1 && u[0] !== 2)) return;
      const id = dec.decode(u.subarray(2, 2 + u[1]));
      return this.onBody(ws, id, u.subarray(2 + u[1]), u[0] === 2);
    }
    let f; try { f = JSON.parse(raw); } catch { return; }
    const p = this.pending.get(f.id);
    if (!p) return;
    if (f.t === "res") {
      const headers = new Headers();
      for (const [k, v] of f.headers || []) headers.append(k, v);
      headers.set("cache-control", headers.get("cache-control") || "no-store");
      const nobody = f.status === 204 || f.status === 304 || f.status === 101 || p.method === "HEAD";
      // With the length known, pass it on: phones show download progress, and Safari wants it
      // for video. (A plain stream would reach the phone without a Content-Length.)
      const len = Number(headers.get("content-length"));
      headers.delete("content-length");
      const { readable, writable } = !nobody && len > 0 && Number.isSafeInteger(len) ? new FixedLengthStream(len) : new TransformStream();
      p.writer = writable.getWriter();
      this.settle(p, new Response(nobody ? null : readable, { status: f.status, headers }));
      if (nobody) { p.writer.close().catch(() => {}); this.pending.delete(f.id); }
    } else if (f.t === "body") {
      this.onBody(ws, f.id, f.data ? unb64(f.data) : EMPTY, !!f.last);
    } else if (f.t === "ack") {
      p.acks++;
      this.poke(p);
    } else if (f.t === "err") {
      // Before its answer started: no answer. Midway through a file: end the phone's download
      // with an error instead of leaving it hanging.
      if (p.writer) { try { p.writer.abort(new Error(f.message || "laptop error")); } catch {} }
      this.settle(p, null);
      this.pending.delete(f.id);
    }
  }

  settle(p, result) {
    if (p.settled) return;
    p.settled = true; p.result = result;
    this.poke(p);
  }

  // A chunk of a laptop's answer: pass it to the phone, then ack it (that paces the laptop).
  onBody(ws, id, data, last) {
    const p = this.pending.get(id);
    if (!p || !p.writer) return;
    const w = p.writer;
    (async () => {
      try {
        if (data.length) await w.write(data);
        if (last) { await w.close(); this.pending.delete(id); }
        ws.send(JSON.stringify({ t: "ack", id }));
      } catch { this.pending.delete(id); try { ws.send(JSON.stringify({ t: "cancel", id })); } catch {} }
    })();
  }

  // A laptop's connection closed: requests waiting on it fail now, not minutes later.
  dropped(ws) {
    for (const [id, p] of this.pending) {
      if (p.ws !== ws) continue;
      if (p.writer) { try { p.writer.abort(new Error("laptop disconnected")); } catch {} }
      this.settle(p, null);
      this.pending.delete(id);
    }
  }

  webSocketClose(ws) { this.dropped(ws); try { ws.close(); } catch {} }
  webSocketError(ws) { this.dropped(ws); }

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
    // The first chunk of the body is kept until a laptop acknowledges the request, so a
    // laptop that never got it is skipped without losing anything.
    const reader = request.body ? request.body.getReader() : null;
    const head = reader ? await readChunk(reader, EMPTY) : { data: EMPTY, carry: EMPTY, done: true };
    for (const l of order) {
      const r = await this.ask(l, request, path, query, head, reader);
      if (r === NOACK) continue; // that laptop never got it
      if (r) return r;
      // It took the request but its connection dropped. Asking again is only safe without
      // a body: a message or a file must never arrive twice.
      if (reader) break;
    }
    return page(502, "Your laptop didn't answer", "It may be asleep or its connection dropped. Try again in a moment.", api);
  }

  // Pass one request to one laptop. Resolves to its Response, NOACK if it never acknowledged
  // the request, or null if it took it but didn't answer.
  async ask(l, request, path, query, head, reader) {
    const ws = l.ws, id = crypto.randomUUID();
    const headers = [];
    for (const k of REQ_HEADERS) { const v = request.headers.get(k); if (v) headers.push([k, v]); }
    const p = { ws, method: request.method, acks: 0, writer: null, settled: false, result: null, wake: [] };
    this.pending.set(id, p);
    let sent = 0;
    const body = (data, last) => {
      ws.send(l.bin ? binFrame(id, data, last) : JSON.stringify({ t: "body", id, data: data.length ? b64(data) : "", last }));
      sent++;
    };
    const give_up = (r) => { this.pending.delete(id); try { ws.send(JSON.stringify({ t: "cancel", id })); } catch {} return r; };
    try {
      // `at`: a laptop that only gets this after ACK_MS (it woke from sleep with old frames
      // queued) drops it, since by then the next laptop has it: nothing runs twice.
      ws.send(JSON.stringify({ t: "req", id, at: Date.now(), method: request.method, path, query: query.replace(/^\?/, ""), headers }));
      body(head.data, head.done);
    } catch {
      this.pending.delete(id);
      return NOACK;
    }
    const ackMs = Number(this.env.ACK_MS) || ACK_MS;
    if (!(await this.until(p, () => p.acks > 0 || p.settled, ackMs))) return give_up(NOACK);
    try {
      // The rest of the body, at most WINDOW chunks ahead of the laptop's acks.
      if (!head.done) {
        let carry = head.carry;
        for (;;) {
          const c = await readChunk(reader, carry);
          carry = c.carry;
          if (!(await this.until(p, () => sent - p.acks < WINDOW || p.settled || !this.pending.has(id), 60000))) return give_up(null);
          if (p.settled || !this.pending.has(id)) break;
          body(c.data, c.done);
          if (c.done) break;
        }
      }
      // Its answer: wait while the laptop is still there.
      const end = Date.now() + (Number(this.env.ANSWER_MS) || ANSWER_MS);
      while (!p.settled && Date.now() < end) {
        await this.until(p, () => p.settled, 10000);
        if (!p.settled && !this.alive(ws)) break;
      }
      if (p.settled) return p.result;
      return give_up(null);
    } catch {
      return give_up(null);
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
