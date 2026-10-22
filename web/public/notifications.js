// Notification delivery only: no fetch interception, caching or background execution.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) => event.waitUntil(self.clients.claim()));
self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  const { sessionId, url } = event.notification.data;
  event.waitUntil(
    (async () => {
      const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
      const client = windows.find(
        (client) => client.frameType === 'top-level' && new URL(client.url).origin === self.location.origin,
      );
      if (client) {
        client.postMessage({ type: 'ash:open-session', sessionId });
        await client.focus();
      } else await self.clients.openWindow(url);
    })(),
  );
});
