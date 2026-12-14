((id, source, local) => {
  if (globalThis.chrome?.runtime?.id === id) return;
  const runtime = Object.freeze({
    id,
    getManifest: () => JSON.parse(source),
    getURL: path => new URL(String(path), 'bowser-extension://' + id + '/').href,
  });
  const api = { runtime, i18n: { getUILanguage: () => navigator.language } };
  if (local) {
    const handler = window.webkit.messageHandlers[id];
    const handlers = new Set();
    const onChanged = Object.freeze({
      addListener: listener => handlers.add(listener),
      removeListener: listener => handlers.delete(listener),
      hasListener: listener => handlers.has(listener),
    });
    const request = (op, arg, callback) => {
      if (typeof arg === 'function') {
        callback = arg;
        arg = null;
      }
      const result = handler.postMessage(JSON.stringify({ op, arg })).then(raw => {
        const data = JSON.parse(raw);
        if (op === 'get') return data;
        if (Object.keys(data).length) for (const listener of handlers) {
          try { listener(data, 'local'); } catch {}
        }
      });
      if (typeof callback === 'function') {
        result.then(callback, () => callback(undefined));
        return;
      }
      return result;
    };
    const area = { onChanged };
    for (const op of ['get', 'set', 'remove', 'clear']) {
      area[op] = (arg, cb) => request(op, arg, cb);
    }
    api.storage = Object.freeze({ local: Object.freeze(area), onChanged });
  }
  for (const name of ['chrome', 'browser']) {
    Object.defineProperty(globalThis, name, { value: Object.freeze(api) });
  }
})
