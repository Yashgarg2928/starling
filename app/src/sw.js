// Starling service worker: shows phone notifications (Web Push) and opens the right
// conversation when one is tapped. Its scope is the console's folder: /m/<mesh>/ on the
// relay, / on a laptop.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));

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
