((id, path, type, channel) => {
  const handler = window.webkit.messageHandlers[id];
  const worker = new Worker(path, {type});
  const send = channel(worker, data => handler.postMessage(data));
  const started = new Promise(resolve => {
    worker.addEventListener('message', ({data}) => {
      if (data === 'ready') resolve(true);
    });
    worker.addEventListener('error', () => resolve(false));
  });
  Object.defineProperty(globalThis, '__bowserExtensionEvent', {value: async (...args) => {
    if (await started) return send(args);
  }});
})
