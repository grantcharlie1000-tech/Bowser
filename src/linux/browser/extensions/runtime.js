((id, source, local, page) => {
  if (globalThis.chrome?.runtime?.id === id) return;
  const handler = window.webkit.messageHandlers[id];
  const request = async (op, arg) => {
    const raw = JSON.stringify({op, arg});
    if (raw.length > 1048576) throw new Error('Extension request exceeds 1 MiB.');
    return JSON.parse(await handler.postMessage(raw));
  };
  let lastError;
  const complete = (result, callback) => {
    if (typeof callback !== 'function') return result;
    result.then(callback, error => {
      lastError = {message: String(error.message || error)};
      try { callback(undefined); } finally { lastError = undefined; }
    });
  };
  const event = first => {
    const listeners = new Set();
    return {
      listeners,
      public: Object.freeze({
        addListener(fn) {
          if (typeof fn !== 'function') throw new TypeError('Expected a function.');
          if (!listeners.size && first) first();
          listeners.add(fn);
        },
        removeListener: fn => { listeners.delete(fn); },
        hasListener: fn => listeners.has(fn),
        hasListeners: () => listeners.size > 0,
      }),
    };
  };
  const changes = event(() => request('observe').catch(() => {}));
  const messages = event(), startup = event(), installed = event(), clicks = event();
  const runtime = Object.freeze({
    id,
    get lastError() { return lastError; },
    getManifest: () => JSON.parse(source),
    getURL: path => new URL(String(path), 'bowser-extension://' + id + '/').href,
    onMessage: messages.public,
    onInstalled: installed.public,
    onStartup: startup.public,
    sendMessage(...args) {
      const cb = typeof args.at(-1) === 'function' ? args.pop() : undefined;
      if (args.length > 1 && args[0] === id) args.shift();
      if (args.length !== 1 && !(args.length === 2 && Object.keys(args[1] || {}).length === 0)) {
        return complete(Promise.reject(new Error('Only this extension can receive messages.')), cb);
      }
      return complete(request('message', {data: args[0], url: location.href}), cb);
    },
  });
  const api = {runtime, i18n: {getUILanguage: () => navigator.language}};
  if (page) api.action = api.browserAction = Object.freeze({onClicked: clicks.public});
  if (local) {
    const area = {onChanged: changes.public};
    for (const op of ['get', 'set', 'remove', 'clear', 'getBytesInUse', 'getKeys']) {
      area[op] = (arg, cb) => {
        if (typeof arg === 'function') {
          cb = arg;
          arg = null;
        }
        const result = request(op, arg);
        return complete(op.startsWith('get') ? result : result.then(() => undefined), cb);
      };
    }
    api.storage = Object.freeze({local: Object.freeze(area), onChanged: changes.public});
  }
  const dispatch = async (owner, name, payload) => {
    if (owner !== id) return;
    const data = JSON.parse(payload);
    if (name === 'message') {
      const sender = Object.freeze({id, url: data.url});
      return new Promise((resolve, reject) => {
        let async = false;
        const answer = value => {
          try { resolve(JSON.stringify({value})); } catch (error) { reject(error); }
        };
        for (const fn of messages.listeners) {
          try {
            const result = fn(data.data, sender, answer);
            if (result === true) async = true;
            if (result && typeof result.then === 'function') {
              async = true;
              result.then(answer, reject);
            }
          } catch (error) { reject(error); }
        }
        if (!async) resolve('');
      });
    }
    const target = {startup, installed, clicks, changes}[name];
    for (const fn of target.listeners) {
      try {
        if (name === 'changes') fn(data, 'local');
        else if (name === 'startup') fn();
        else fn(data);
      } catch {}
    }
  };
  Object.defineProperty(globalThis, '__bowserExtensionEvent', {value: dispatch});
  for (const name of ['chrome', 'browser']) {
    Object.defineProperty(globalThis, name, {value: Object.freeze(api)});
  }
})
