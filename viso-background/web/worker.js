// viso-background: the service worker's half. Each sync or periodic sync the
// page asked for (tagged `viso-background:<id>`) is handed to the app's open
// pages, which run the task and answer whether it succeeded; a page that
// starts listening later is handed the syncs still waiting. A one-off sync no
// page ran fails, so the browser retries it later.
(() => {
  const PREFIX = 'viso-background:';
  // How long the pages may take to run a task, in milliseconds.
  const PATIENCE = 4 * 60 * 1000;
  // The syncs waiting for a page's answer.
  const waiting = new Set();

  /** Ask the sync's next page to run it, one page at a time. */
  function next(sync) {
    const client = sync.pages.shift();
    if (!client) {
      sync.asking = false;
      return;
    }
    sync.asking = true;
    sync.current = client.id;
    const channel = new MessageChannel();
    channel.port1.onmessage = (message) => {
      if (message.data === true || message.data === false) {
        sync.done(message.data);
      } else {
        // Null: the page has no such task.
        next(sync);
      }
    };
    client.postMessage({ visoBackground: sync.id, periodic: sync.periodic }, [channel.port2]);
  }

  async function run(tag, periodic) {
    const id = tag.slice(PREFIX.length);
    const pages = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    const ran = await new Promise((resolve) => {
      const sync = { id, periodic, pages, asking: false, current: null, done: null };
      const timer = setTimeout(() => sync.done(false), PATIENCE);
      sync.done = (success) => {
        if (waiting.delete(sync)) {
          clearTimeout(timer);
          resolve(success);
        }
      };
      waiting.add(sync);
      next(sync);
    });
    if (!ran && !periodic) {
      throw new Error(`viso-background: ${id} did not run`);
    }
  }

  self.addEventListener('message', (event) => {
    if (event.data && event.data.visoBackgroundReady === true && event.source) {
      waiting.forEach((sync) => {
        if (sync.asking && sync.current === event.source.id) {
          // Asked before it listened: ask again.
          sync.pages.unshift(event.source);
          next(sync);
        } else {
          sync.pages.push(event.source);
          if (!sync.asking) {
            next(sync);
          }
        }
      });
    }
  });
  self.addEventListener('sync', (event) => {
    if (event.tag.startsWith(PREFIX)) {
      event.waitUntil(run(event.tag, false));
    }
  });
  self.addEventListener('periodicsync', (event) => {
    if (event.tag.startsWith(PREFIX)) {
      event.waitUntil(run(event.tag, true));
    }
  });
})();
