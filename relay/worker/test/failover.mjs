// Relay failover test: two fake laptops, one goes silent (half-open, like a laptop that
// lost Wi-Fi). Run against `npx wrangler dev --port 8787 --var STALE_MS:4000 --var FIRST_BYTE_MS:2000`.
//   node test/failover.mjs
const BASE = process.env.RELAY || "http://127.0.0.1:8787";
const MESH = "0123456789abcdef0123456789abcdef";
const SECRET = "test-secret-".padEnd(40, "x");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function laptop(device, rev) {
  const ws = new WebSocket(`${BASE.replace("http", "ws")}/m/${MESH}/_relay?device=${device}&rev=${rev}`, { headers: { Authorization: `Bearer ${SECRET}` } });
  const me = { device, ws, silent: false, got: [] };
  ws.onmessage = (e) => {
    if (me.silent || e.data === "pong") return;
    const f = JSON.parse(e.data);
    if (f.t === "req") me.got.push(`${f.method} ${f.path}`);
    if (f.t === "body" && f.last) {
      ws.send(JSON.stringify({ t: "ack", id: f.id }));
      ws.send(JSON.stringify({ t: "res", id: f.id, status: 200, headers: [["content-type", "text/plain"]] }));
      ws.send(JSON.stringify({ t: "body", id: f.id, data: Buffer.from(`from ${device}`).toString("base64"), last: true }));
    }
  };
  me.ping = setInterval(() => { if (!me.silent && ws.readyState === 1) ws.send("ping"); }, 1000);
  me.open = new Promise((r) => (ws.onopen = r));
  return me;
}

async function get(path, device, method = "GET") {
  const t = Date.now();
  const r = await fetch(`${BASE}/m/${MESH}${path}`, { method, headers: device ? { "X-Starling-Device": device } : {}, body: method === "POST" ? "{}" : undefined });
  return { status: r.status, text: (await r.text()).slice(0, 60), ms: Date.now() - t };
}

let fail = 0;
const check = (name, ok, got) => { console.log(`${ok ? "ok  " : "FAIL"} ${name}: ${JSON.stringify(got)}`); if (!ok) fail++; };

const mac = laptop("mac", 14), win = laptop("win", 13);
await Promise.all([mac.open, win.open]);
await sleep(300);
let r = await get("/api/state", "mac"); check("phone's laptop answers", r.text === "from mac", r);
r = await get("/api/state", "win"); check("picked laptop answers", r.text === "from win", r);
r = await get("/", null); check("page from newest console", r.text === "from mac", r);

await sleep(5000); // idle, only pings: both must still count as online
r = await get("/api/state", "mac"); check("idle laptop that pings stays online", r.text === "from mac" && r.ms < 1500, r);

mac.silent = true; // Wi-Fi gone: socket left open, no pings, no answers
r = await get("/api/state", "mac"); check("GET fails over to the other laptop", r.text === "from win" && r.ms < 5000, r);
await sleep(4500); // past STALE_MS
r = await get("/api/state", "mac"); check("silent laptop skipped at once", r.text === "from win" && r.ms < 1500, r);
r = await get("/", null); check("page served by a live laptop", r.text === "from win" && r.ms < 1500, r);
r = await get("/api/send", "mac", "POST"); check("message goes to a live laptop", r.text === "from win" && r.ms < 1500, r);
check("silent laptop got no message", !mac.got.includes("POST /api/send"), mac.got);

win.silent = true; clearInterval(win.ping);
await sleep(4500);
r = await get("/api/state", "win"); check("no live laptop: clear message", r.status === 503, r);

for (const l of [mac, win]) { clearInterval(l.ping); l.ws.close(); }
console.log(fail ? `${fail} failed` : "all passed");
process.exit(fail ? 1 : 0);
