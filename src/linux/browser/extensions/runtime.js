((id, source, local, page, handler = window.webkit.messageHandlers[id]) => {
  if (globalThis.chrome?.runtime?.id === id) return;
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
  const frameId = page ? undefined : self === top ? 0 : 1 + (crypto.getRandomValues(new Uint32Array(1))[0] >>> 2);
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
      return complete(request('message', {data: args[0], url: location.href, frameId}), cb);
    },
  });
  const api = {runtime, i18n: {getUILanguage: () => navigator.language}};
  const created = event(), activated = event(), updated = event(), removed = event();
  if (page) {
    const grants = JSON.parse(source).permissions || [];
    api.action = api.browserAction = Object.freeze({onClicked: clicks.public});
    api.tabs = Object.freeze({
      onCreated: created.public,
      onActivated: activated.public,
      onUpdated: updated.public,
      onRemoved: removed.public,
      query: (q, cb) => complete(request('query', q), cb),
      get: (tabId, cb) => complete(request('getTab', {tabId}), cb),
      sendMessage(tabId, data, options, cb) {
        if (typeof options === 'function') { cb = options; options = undefined; }
        return complete(request('sendTab', {tabId, data, options}), cb);
      },
    });
    if (grants.includes('declarativeNetRequest')) {
      const rules = {};
      for (const op of ['getDynamicRules', 'getEnabledRulesets', 'updateDynamicRules', 'updateEnabledRulesets']) {
        rules[op] = (details, cb) => {
          if (typeof details === 'function') { cb = details; details = undefined; }
          const result = request('network', {op, details});
          return complete(op.startsWith('get') ? result : result.then(() => undefined), cb);
        };
      }
      api.declarativeNetRequest = Object.freeze(rules);
    }
    if (grants.includes('scripting')) api.scripting = Object.freeze({
      executeScript: (details, cb) => complete(request('executeScript', details), cb),
    });
  }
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
      const sender = Object.freeze({id, url: data.url, tab: data.tab || undefined, frameId: data.frameId});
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
    const target = {startup, installed, clicks, changes, created, activated, updated, removed}[name];
    for (const fn of target.listeners) {
      try {
        if (name === 'changes') fn(data, 'local');
        else if (name === 'startup') fn();
        else if (Array.isArray(data)) fn(...data);
        else fn(data);
      } catch {}
    }
  };
  Object.defineProperty(globalThis, '__bowserExtensionEvent', {value: dispatch});
  for (const name of ['chrome', 'browser']) {
    Object.defineProperty(globalThis, name, {value: Object.freeze(api)});
  }
})
