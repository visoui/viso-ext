// viso-push: the service worker's half. A push is handed to the app's visible
// pages, or shown as a notification when none is; opening the notification
// focuses a page of the app, or opens one at the message's link, and hands it
// the message, whose link the page goes to. The
// payload is JSON, `{"notification": {"title", "body", "image"}, "data": {...}}`; any
// other JSON object is all data, and text is the data's `message`.
(() => {
  // How long a page opened for a notification may take to listen, in ms.
  const PATIENCE = 30 * 1000;
  // Opened messages waiting for a page that listens, with their resolvers.
  const waiting = [];

  const text = (value) => (typeof value === 'string' ? value : JSON.stringify(value));

  function strings(object) {
    const out = {};
    for (const [key, value] of Object.entries(object || {})) {
      if (value !== undefined && value !== null) {
        out[key] = text(value);
      }
    }
    return out;
  }

  /** A push's payload as a message: `{ data, title, body, image }`. */
  function parse(payload) {
    if (!payload) {
      return { data: {} };
    }
    let json;
    try {
      json = payload.json();
    } catch (_) {
      return { data: { message: payload.text() } };
    }
    if (json === null || typeof json !== 'object' || Array.isArray(json)) {
      return { data: { message: text(json) } };
    }
    if ('notification' in json || 'data' in json) {
      const notification = json.notification || {};
      const data = strings(json.data);
      return {
        data,
        title: notification.title,
        body: notification.body,
        image: notification.image || data.image,
      };
    }
    return { data: strings(json) };
  }

  /** The message's `link`, when it is a page of the app's origin; else none. */
  function linked(message) {
    const link = message.data && message.data.link;
    if (!link) {
      return null;
    }
    try {
      const url = new URL(link, self.registration.scope);
      return url.origin === self.location.origin ? url.href : null;
    } catch (_) {
      return null;
    }
  }

  const pages = () => self.clients.matchAll({ type: 'window', includeUncontrolled: true });

  async function push(event) {
    const message = parse(event.data);
    const visible = (await pages()).filter((page) => page.visibilityState === 'visible');
    if (visible.length) {
      visible.forEach((page) => page.postMessage({ visoPush: message }));
      return;
    }
    const title = message.title || new URL(self.registration.scope).host;
    const options = { body: message.body || '', data: { visoPush: message } };
    if (message.image) {
      options.image = message.image;
    }
    await self.registration.showNotification(title, options);
  }

  async function open(message) {
    message.opened = true;
    const open = await pages();
    if (open.length) {
      const page = open[0];
      try {
        await page.focus();
      } catch (_) {
        // Focus is a courtesy.
      }
      page.postMessage({ visoPush: message });
      return;
    }
    // No page: open one, and hand it the message once it listens.
    await new Promise((resolve) => {
      const timer = setTimeout(resolve, PATIENCE);
      waiting.push({ message, done: () => (clearTimeout(timer), resolve()) });
      self.clients.openWindow(linked(message) || self.registration.scope).catch(resolve);
    });
  }

  self.addEventListener('push', (event) => event.waitUntil(push(event)));
  self.addEventListener('notificationclick', (event) => {
    const data = event.notification.data;
    if (!data || !data.visoPush) {
      return;
    }
    event.notification.close();
    event.waitUntil(open(data.visoPush));
  });
  self.addEventListener('message', (event) => {
    if (event.data && event.data.visoPushReady === true && event.source) {
      while (waiting.length) {
        const { message, done } = waiting.shift();
        event.source.postMessage({ visoPush: message });
        done();
      }
    }
  });
})();
