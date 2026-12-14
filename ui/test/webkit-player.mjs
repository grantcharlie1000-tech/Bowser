import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

const script = readFileSync(new URL('../../src/blocker/webkit/youtube.js', import.meta.url), 'utf8');
const keys = ['adPlacements', 'playerAds', 'adSlots', 'adBreakHeartbeatParams'];

function page(url = 'https://www.youtube.com/watch?v=example') {
  class Response {
    constructor(url, value) { this.url = url; this.value = value; }
    async json() { return this.value; }
    async text() { return this.value; }
  }
  class Request {
    readyState = 4;
    responseType = 'text';
    get responseText() { return this.body; }
    get response() { return this.body; }
  }
  const window = { location: new URL(url), Response, XMLHttpRequest: Request, URL };
  runInNewContext(script, { ...window, window })(keys);
  return window;
}

test('the WebKit player filter only touches the initial player on a watch page', () => {
  for (const url of ['https://www.youtube.com/watch', 'https://notyoutube.com/watch', 'https://youtube.com/feed']) {
    const w = page(url);
    w.ytInitialPlayerResponse = { adSlots: [1], videoDetails: { playerAds: 1 } };
    assert.equal('adSlots' in w.ytInitialPlayerResponse, url !== 'https://www.youtube.com/watch');
    assert.equal(w.ytInitialPlayerResponse.videoDetails.playerAds, 1);
  }
});

test('WebKit filters same-origin player replies and preserves other endpoints and malformed text', async () => {
  const w = page();
  const data = () => [{ adPlacements: [1], playerResponse: { playerAds: [3], streamingData: 'kept' } }, null];
  const wanted = [{ playerResponse: { streamingData: 'kept' } }, null];
  const player = 'https://www.youtube.com/youtubei/v1/player?key=x';
  assert.deepEqual(await new w.Response(player, data()).json(), wanted);
  for (const url of [player, 'https://www.youtube.com/youtubei/v1/get_watch']) {
    assert.deepEqual(JSON.parse(await new w.Response(url, JSON.stringify(data())).text()), wanted);
    assert.equal(await new w.Response(url, 'broken').text(), 'broken');
    const xhr = new w.XMLHttpRequest();
    xhr.responseURL = url;
    xhr.body = JSON.stringify(data());
    assert.deepEqual(JSON.parse(xhr.responseText), wanted);
    xhr.responseType = 'json';
    xhr.body = data();
    assert.deepEqual(xhr.response, wanted);
  }
  for (const url of ['https://other.example/youtubei/v1/player', 'https://www.youtube.com/youtubei/v1/next', '']) {
    assert.deepEqual(await new w.Response(url, data()).json(), data());
  }
});
