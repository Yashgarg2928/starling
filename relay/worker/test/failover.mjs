// Relay tests with fake laptops. Run against
//   npx wrangler dev --port 8787 --var STALE_MS:4000 --var ACK_MS:2000
// then: node test/failover.mjs
import { createHash } from "node:crypto";
const BASE = process.env.RELAY || "http://127.0.0.1:8787";
const MESH = "0123456789abcdef0123456789abcdef";
const SECRET = "test-secret-".padEnd(40, "x");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const sha = (b) => createHash("sha256").update(b).digest("hex").slice(0, 16);

// A fake laptop. `answer(req, body)` returns {status, headers, body:Buffer, delay}.
function laptop(device, rev, { bin = false, answer } = {}) {
  const ws = new WebSocket(`${BASE.replace("http", "ws")}/m/${MESH}/_relay?device=${device}&rev=${rev}${bin ? "&bin=1" : ""}`, { headers: { Authorization: `Bearer ${SECRET}` } });
  ws.binaryType = "arraybuffer";
  const me = { device, ws, silent: false, got: [], hello: null, bodies: {}, reqs: {}, acks: {}, queue: [] };
  // While silent (asleep), frames wait in the network; wake() gets them all at once.
  me.wake = () => { me.silent = false; const q = me.queue; me.queue = []; for (const e of q) ws.onmessage(e); };
  const reply = async (id) => {
    const req = me.reqs[id], body = Buffer.concat(me.bodies[id] || []);
    const a = answer ? answer(req, body) : { status: 200, body: Buffer.from(`from ${device}`) };
    if (a.delay) await sleep(a.delay);
    if (me.silent) return;
    ws.send(JSON.stringify({ t: "res", id, status: a.status || 200, headers: a.headers || [["content-type", "text/plain"]] }));
    const data = a.body || Buffer.alloc(0), CH = 256 * 1024;
    let sent = 0; me.acks[id] = 0;
    for (let o = 0; o === 0 || o < data.length; o += CH) {
      while (sent - me.acks[id] >= 16) await sleep(5);
      const c = data.subarray(o, o + CH), last = o + CH >= data.length;
      if (me.hello?.bin) { const idb = Buffer.from(id); ws.send(Buffer.concat([Buffer.from([last ? 2 : 1, idb.length]), idb, c])); }
      else ws.send(JSON.stringify({ t: "body", id, data: c.toString("base64"), last }));
      sent++;
    }
  };
  const onBody = (id, data, last) => {
    if (!me.reqs[id]) return; // dropped (too late)
    (me.bodies[id] ||= []).push(data);
    ws.send(JSON.stringify({ t: "ack", id }));
    if (last) reply(id);
  };
  ws.onmessage = (e) => {
    if (me.silent) { me.queue.push(e); return; }
    if (e.data === "pong") return;
    if (typeof e.data !== "string") {
      const u = Buffer.from(e.data), n = u[1];
      return onBody(u.subarray(2, 2 + n).toString(), u.subarray(2 + n), u[0] === 2);
    }
    const f = JSON.parse(e.data);
    if (f.t === "hello") me.hello = f;
    if (f.t === "req") {
      if (me.hello && f.at && Date.now() - f.at > me.hello.ack_ms - 1000) { me.got.push(`late ${f.method} ${f.path}`); return; }
      me.got.push(`${f.method} ${f.path}`); me.reqs[f.id] = f;
    }
    if (f.t === "body") onBody(f.id, Buffer.from(f.data || "", "base64"), f.last);
    if (f.t === "ack" && f.id in me.acks) me.acks[f.id]++;
  };
  me.ping = setInterval(() => { if (!me.silent && ws.readyState === 1) ws.send("ping"); }, 1000);
  me.open = new Promise((r) => (ws.onopen = r));
  return me;
}

async function get(path, device, method = "GET", body) {
  const t = Date.now();
  const r = await fetch(`${BASE}/m/${MESH}${path}`, { method, headers: device ? { "X-Starling-Device": device } : {}, body: method === "POST" ? (body ?? "{}") : undefined });
  const buf = Buffer.from(await r.arrayBuffer());
  return { status: r.status, text: buf.toString().slice(0, 60), len: buf.length, sha: sha(buf), clen: r.headers.get("content-length"), ms: Date.now() - t };
}

let fail = 0;
const check = (name, ok, got) => { console.log(`${ok ? "ok  " : "FAIL"} ${name}: ${JSON.stringify(got)}`); if (!ok) fail++; };

const big = Buffer.alloc(3 * 1024 * 1024 + 12345); for (let i = 0; i < big.length; i++) big[i] = (i * 7 + 3) & 255;
const mac = laptop("mac", 14, {
  bin: true,
  answer: (req, body) => req.path === "/api/file" ? { body: big, headers: [["content-type", "video/mp4"], ["content-length", String(big.length)]] }
    : req.path === "/api/upload" ? { body: Buffer.from(`got ${body.length} ${sha(body)}`) }
    : req.path === "/api/slow" ? { delay: 3500, body: Buffer.from("slow but there") }
    : { body: Buffer.from("from mac") },
});
const win = laptop("win", 13); // an older laptop: JSON frames only
await Promise.all([mac.open, win.open]);
await sleep(300);
check("binary laptop got hello", mac.hello?.bin === 1 && typeof mac.hello.now === "number", mac.hello);
check("old laptop got no hello", win.hello === null, win.hello);
let r = await get("/api/state", "mac"); check("phone's laptop answers", r.text === "from mac", r);
r = await get("/api/state", "win"); check("picked laptop answers", r.text === "from win", r);
r = await get("/", null); check("page from newest console", r.text === "from mac", r);
r = await get("/api/file", "mac"); check("file over binary frames arrives intact", r.len === big.length && r.sha === sha(big), { len: r.len, ms: r.ms });
check("file has its Content-Length", r.clen === String(big.length), r.clen);
const up = Buffer.alloc(1024 * 1024 + 777, 9);
r = await get("/api/upload", "mac", "POST", up); check("upload over binary frames arrives intact", r.text === `got ${up.length} ${sha(up)}`, r.text);
r = await get("/api/slow", "mac"); check("slow laptop that has the request isn't skipped", r.text === "slow but there", r);

await sleep(5000); // idle, only pings: both must still count as online
r = await get("/api/state", "mac"); check("idle laptop that pings stays online", r.text === "from mac" && r.ms < 1500, r);

mac.silent = true; // Wi-Fi gone: socket left open, no pings, no answers
r = await get("/api/state", "mac"); check("GET fails over to the other laptop", r.text === "from win" && r.ms < 4000, r);
r = await get("/api/send", "mac", "POST"); check("message fails over before the laptop is marked gone", r.text === "from win" && r.ms < 4000, r);
await sleep(1500);
mac.wake(); // it wakes up and gets the frames it missed: too late to run them
await sleep(500);
check("woken laptop drops the requests it got too late", !mac.got.includes("POST /api/send"), mac.got);
mac.silent = true;
await sleep(4500); // past STALE_MS
r = await get("/api/state", "mac"); check("silent laptop skipped at once", r.text === "from win" && r.ms < 1500, r);
r = await get("/", null); check("page served by a live laptop", r.text === "from win" && r.ms < 1500, r);
r = await get("/api/send", "mac", "POST"); check("message goes to a live laptop", r.text === "from win" && r.ms < 1500, r);

// A laptop that takes a request and then disconnects: the GET goes to another one at once.
const third = laptop("third", 15, { answer: () => ({ delay: 60000 }) });
await third.open; await sleep(300);
setTimeout(() => third.ws.close(), 1000);
r = await get("/api/state", null); check("laptop that drops mid-request: answered by another", r.text === "from win" && r.ms < 4000, r);

win.silent = true; clearInterval(win.ping);
await sleep(4500);
r = await get("/api/state", "win"); check("no live laptop: clear message", r.status === 503, r);

for (const l of [mac, win, third]) { clearInterval(l.ping); try { l.ws.close(); } catch {} }
console.log(fail ? `${fail} failed` : "all passed");
process.exit(fail ? 1 : 0);
