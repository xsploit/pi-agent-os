// Tuse notifications: shows what the Pi pushes, and opens the right chat when tapped.
// It never talks to the Pi and holds no key; the push arrives already decrypted by the browser.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', event => event.waitUntil(self.clients.claim()));

self.addEventListener('push', event => {
  let message = {};
  try { message = event.data ? event.data.json() : {}; } catch { message = {body: event.data?.text() || ''}; }
  event.waitUntil((async () => {
    // a reply you are looking at needs no notification; a question that waits for your OK always gets one
    const windows = await self.clients.matchAll({type: 'window', includeUncontrolled: true});
    const watching = windows.some(w => w.visibilityState === 'visible' && w.focused) && message.kind !== 'approval' && message.kind !== 'test';
    // Chrome allows a push with nothing shown while the app is in front; Safari and Firefox count it against the site
    if (watching && self.navigator.userAgentData) return;
    await self.registration.showNotification(message.title || 'Tuse', {
      body: message.body || '',
      tag: message.tag || undefined,
      renotify: Boolean(message.tag),
      icon: '/icon-192.png',
      requireInteraction: message.kind === 'approval',
      data: {url: message.url || '/'},
    });
    if (watching) (await self.registration.getNotifications({tag: message.tag})).forEach(n => n.close());
  })());
});

self.addEventListener('notificationclick', event => {
  event.notification.close();
  const url = new URL(event.notification.data?.url || '/', self.location.origin);
  if (url.origin !== self.location.origin) return;
  event.waitUntil((async () => {
    const windows = await self.clients.matchAll({type: 'window', includeUncontrolled: true});
    const open = windows.find(w => new URL(w.url).origin === url.origin);
    if (open) {
      open.postMessage({open: url.pathname + url.search});
      return open.focus();
    }
    return self.clients.openWindow(url.href);
  })());
});
