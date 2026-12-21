// Starling service worker: shows phone notifications (Web Push) and opens the right
// conversation when one is tapped. Its scope is the console's folder: /m/<mesh>/ on the
// relay, / on a laptop.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));

// Opening the app with no connection (or with the relay down) used to show iOS's empty white
// page. Page loads now get a small offline screen instead, which retries by itself. Nothing
// else is intercepted or cached: the app itself always comes fresh from the laptop.
const OFFLINE = `<!doctype html><html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover"><title>Starling</title>
<style>html,body{margin:0;height:100%;background:#0b0d12;color:#e9ecf2;font:16px/1.5 -apple-system,system-ui,sans-serif}
body{display:flex;align-items:center;justify-content:center;padding:24px;box-sizing:border-box;text-align:center}
h1{font-size:28px;margin:0 0 6px}p{color:#8a92a6;margin:0}
button{margin-top:20px;font:inherit;font-weight:600;border:0;border-radius:10px;height:40px;padding:0 16px;background:#e9ecf2;color:#0b0d12}</style></head>
<body><div><h1>Starling</h1><p>Can't reach Starling right now. Check your connection; this retries by itself.</p>
<button onclick="location.reload()">Try again</button></div>
<script>addEventListener('online',()=>location.reload());setInterval(()=>{if(!document.hidden)location.reload()},15000);</script>
</body></html>`;

// Share to Starling from another app (Android, Windows: the installed app is a share target).
// The shared things wait in the Cache API until the page sends them (#/share/<id>).
self.addEventListener('fetch', e => {
  if (e.request.method !== 'POST' || new URL(e.request.url).pathname !== new URL('share-target', self.registration.scope).pathname) return;
  e.respondWith((async () => {
    const id = Date.now().toString(36) + Math.random().toString(36).slice(2, 8);
    try {
      const fd = await e.request.formData(), c = await caches.open('starling-share'), files = [];
      let i = 0;
      for (const f of fd.getAll('files')) {
        if (typeof f === 'string' || i >= 20) continue;
        await c.put(`share/${id}/f${i}`, new Response(f));
        files.push({ i, name: f.name || `shared-${i + 1}`, type: f.type || '' });
        i++;
      }
      const s = k => (typeof fd.get(k) === 'string' ? fd.get(k) : '');
      await c.put(`share/${id}/meta`, new Response(JSON.stringify({ title: s('title'), text: s('text'), url: s('url'), files }), { headers: { 'content-type': 'application/json' } }));
    } catch {}
    return Response.redirect(new URL(`./#/share/${id}`, self.registration.scope).href, 303);
  })());
});

self.addEventListener('fetch', e => {
  // Only opening the app itself (not downloads or files opened in a tab).
  if (e.request.mode !== 'navigate') return;
  if (new URL(e.request.url).pathname !== new URL(self.registration.scope).pathname) return;
  e.respondWith((async () => {
    let t;
    const late = new Promise((_, no) => { t = setTimeout(() => no(new Error('timeout')), 25000); });
    try {
      // (A navigation request can't be re-created with an AbortSignal, so race a timer instead.)
      return await Promise.race([fetch(e.request), late]);
    } catch {
      return new Response(OFFLINE, { headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' } });
    } finally {
      clearTimeout(t);
    }
  })());
});

self.addEventListener('push', e => {
  let d = {};
  try { d = e.data ? e.data.json() : {}; } catch { d = { body: e.data ? e.data.text() : '' }; }
  const badge = typeof d.badge === 'number' && self.navigator.setAppBadge
    ? (d.badge > 0 ? self.navigator.setAppBadge(d.badge) : self.navigator.clearAppBadge()).catch(() => {})
    : Promise.resolve();
  e.waitUntil(Promise.all([badge, self.registration.showNotification(d.title || 'Starling', {
    body: d.body || '',
    tag: d.tag || undefined,
    icon: 'icon.png',
    badge: 'icon.png',
    data: { url: d.url || '#/inbox' },
  })]));
});

self.addEventListener('notificationclick', e => {
  e.notification.close();
  const target = new URL(self.registration.scope).href + (e.notification.data?.url || '#/inbox');
  e.waitUntil((async () => {
    const all = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    for (const c of all) {
      if (c.url.startsWith(self.registration.scope)) { await c.focus(); return c.navigate(target); }
    }
    return self.clients.openWindow(target);
  })());
});
