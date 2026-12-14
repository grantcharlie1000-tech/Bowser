// WebKitGTK has no response-body filter. Limit changes to the initial watch
// player and the two same-origin player JSON replies read by this document.
(keys => {
  const watch = /(^|\.)youtube\.com$/.test(location.hostname);
  if (!watch && !/(^|\.)youtube-nocookie\.com$/.test(location.hostname)) return;
  const clean = value => {
    let changed = false;
    if (value && typeof value === 'object' && !Array.isArray(value)) {
      for (const key of keys) {
        if (Object.hasOwn(value, key) && Reflect.deleteProperty(value, key)) changed = true;
      }
    }
    return changed;
  };
  if (watch && location.pathname === '/watch' && !Object.hasOwn(window, 'ytInitialPlayerResponse')) {
    let current;
    Object.defineProperty(window, 'ytInitialPlayerResponse', {
      configurable: true, enumerable: true,
      get: () => current,
      set(value) {
        current = value;
        try { clean(value); } catch {}
      },
    });
  }
  const player = url => {
    if (!url) return false;
    const target = new URL(url);
    return target.origin === location.origin &&
      ['/youtubei/v1/player', '/youtubei/v1/get_watch'].includes(target.pathname);
  };
  const filter = (input, text) => {
    if (text && (typeof input !== 'string' || input.length > 8 * 1024 * 1024)) return input;
    const data = text ? JSON.parse(input) : input;
    let changed = false;
    for (const value of Array.isArray(data) ? data : [data]) {
      if (clean(value)) changed = true;
      if (clean(value?.playerResponse)) changed = true;
    }
    return changed && text ? JSON.stringify(data) : input;
  };
  for (const key of ['json', 'text']) {
    const read = Response.prototype[key];
    Response.prototype[key] = function (...args) {
      const result = read.apply(this, args);
      if (!player(this.url)) return result;
      return result.then(data => {
        try { return filter(data, key === 'text'); } catch { return data; }
      });
    };
  }
  for (const key of ['response', 'responseText']) {
    const proto = XMLHttpRequest.prototype;
    const prop = Object.getOwnPropertyDescriptor(proto, key);
    if (!prop?.get || !prop.configurable) continue;
    Object.defineProperty(proto, key, {
      ...prop,
      get() {
        const value = prop.get.call(this);
        if (this.readyState !== 4 || !player(this.responseURL)) return value;
        try {
          if (this.responseType === 'json') return filter(value, false);
          if (!this.responseType || this.responseType === 'text') return filter(value, true);
        } catch {}
        return value;
      },
    });
  }
})
