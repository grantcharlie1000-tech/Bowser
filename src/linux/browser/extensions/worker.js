// Use a separate reply port for each request. Storage calls can complete
// during worker startup, before the first runtime event is delivered.
((target, receive) => {
  target.addEventListener('message', async event => {
    const reply = event.ports[0];
    if (!reply) return;
    event.stopImmediatePropagation();
    try {
      reply.postMessage({value: await receive(event.data)});
    } catch (error) {
      reply.postMessage({error: String(error.message || error)});
    } finally {
      reply.close();
    }
  });
  return data => new Promise((resolve, reject) => {
    const channel = new MessageChannel();
    const port = channel.port1;
    const timer = setTimeout(() => {
      port.close();
      reject(new Error('Extension reply timed out.'));
    }, 12000);
    port.onmessage = ({data}) => {
      clearTimeout(timer);
      port.close();
      if (data.error) reject(new Error(data.error));
      else resolve(data.value);
    };
    target.postMessage(data, [channel.port2]);
  });
})
