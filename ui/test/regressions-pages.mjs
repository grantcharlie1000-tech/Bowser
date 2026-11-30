// Property regressions for page and panel fixes: notes, sessions, extensions, store, downloads,
// history page, settings rows, layout presets, tab-drag bands and the chrome handshake.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { bundle, check, fc } from './regressions-lib.mjs';

globalThis.window = { chrome: { webview: { postMessage() {}, addEventListener() {} } } };
const notes = await bundle('panels/notes-logic.ts');
const sessions = await bundle('panels/sessions-logic.ts');
const extensions = await bundle('extensions-logic.ts');
const store = await bundle('store-logic.ts');
const downloads = await bundle('downloads-logic.ts');
const history = await bundle('history-page-logic.ts');
const settings = await bundle('settings-page-logic.ts');
const layout = await bundle('layout-logic.ts');
const drag = await bundle('tab-drag-logic.ts');
const handshake = await bundle('chrome-handshake.ts');

test('deeda689d: notes and tasks keep any safe-integer id, as the host makes them from microseconds', () => {
  check(fc.property(fc.integer({ min: 1, max: Number.MAX_SAFE_INTEGER }), fc.integer({ min: 1, max: Number.MAX_SAFE_INTEGER }), (noteId, taskId) => {
    fc.pre(noteId !== taskId);
    const snap = { notes: [{ id: noteId, title: 'T', body: '', addr: '', created: 1, folder: 0 }], tasks: [{ id: taskId, text: 'x', complete: false }], folders: [], sort: 'date' };
    const out = notes.parseNotesSnapshot(snap);
    assert.deepEqual([out?.notes[0].id, out?.tasks[0].id], [noteId, taskId]);
  }));
});

test('825109788: a session name is counted in characters, as Rust counts it', () => {
  const char = fc.constantFrom('a', 'é', '😀', '👍🏽', '中');
  check(fc.property(fc.array(char, { minLength: 1, maxLength: sessions.MAX_NAME + 5 }), (chars) => {
    const name = chars.join('');
    assert.equal(sessions.validName(name), [...name].length <= sessions.MAX_NAME, `${[...name].length} characters`);
  }));
});

const extItem = fc.record({ enabled: fc.boolean(), failure: fc.constantFrom('', 'failed to load'), options: fc.boolean(), popup: fc.boolean() });
test('92b73e53d / 92c5e0bd3: Bowser offers an extension page only for a running extension that declares it', () => {
  check(fc.property(extItem, (item) => {
    assert.equal(extensions.running(item), item.enabled && item.failure === '');
    const offered = extensions.running(item) && item.options;
    if (!item.enabled || item.failure !== '' || !item.options) assert.equal(offered, false);
  }));
});

const id32 = 'a'.repeat(32);
const storeSnap = (extra) => ({ shown: true, catalogue: [], phase: 'idle', requestId: '', extensionId: id32, name: '', version: '', error: '', restart: false, permissions: [], hostPermissions: [], contentScripts: [], contentScriptDeclarations: [], optionalPermissions: [], optionalHostPermissions: [], ...extra });
test('8160845a8: store text is measured in characters, and a review always names a real extension id', () => {
  const char = fc.constantFrom('a', '😀', 'é');
  check(fc.property(fc.array(char, { minLength: 1, maxLength: 4200 }), (chars) => {
    const name = chars.join('');
    const out = store.parseStoreSnapshot(storeSnap({ name }));
    assert.equal(out !== null, [...name].length <= 4096, `${[...name].length} characters, ${name.length} units`);
  }), 40);
  check(fc.property(fc.oneof(fc.constant(id32), fc.string({ maxLength: 40 })), (extensionId) => {
    const out = store.parseStoreSnapshot(storeSnap({ phase: 'review', requestId: 'r-1', name: 'X', version: '1', extensionId }));
    assert.equal(out !== null, /^[a-p]{32}$/.test(extensionId));
  }));
});

const dlState = fc.constantFrom(...downloads.DL_STATES);
test('5b25ba378: a download of unknown size never reads as finished, empty or "of 0 B"', () => {
  check(fc.property(dlState, fc.integer({ min: 0, max: 1e9 }), fc.integer({ min: -1, max: 0 }), fc.integer({ min: 0, max: 99999 }), fc.integer({ min: 0, max: 1e7 }), (state, got, total, eta, bps) => {
    const entry = { state, got, total, eta, bps, err: '' };
    if (state === 'active' || state === 'paused') assert.equal(downloads.fraction(entry), null, 'indeterminate bar');
    for (const where of ['bubble', 'page']) assert.doesNotMatch(downloads.statusText(entry, where), /of 0 B|of -/);
    assert.doesNotMatch(downloads.progressText(got, total), / of /);
  }));
});

test('6c65b1248: the "History is off" view names a Settings row that exists', () => {
  const labels = new Set(settings.ROWS.map((row) => row.label));
  check(fc.property(fc.string({ maxLength: 8 }), fc.nat(400), (query, days) => {
    const view = history.emptyView({ state: 'off', query, days });
    const named = /Turn on (\S+) in/.exec(view.body)?.[1];
    assert.ok(named !== undefined && labels.has(named), view.body);
  }), 20);
});

test('8808ffc08: no two settings rows share an id or a label within a section', () => {
  check(fc.property(fc.nat(settings.ROWS.length - 1), fc.nat(settings.ROWS.length - 1), (i, j) => {
    fc.pre(i !== j);
    const [a, b] = [settings.ROWS[i], settings.ROWS[j]];
    assert.notEqual(a.id, b.id);
    if (a.section === b.section) assert.notEqual(a.label, b.label, `${a.id} / ${b.id}`);
  }), 2000);
});

test('46a8e4ea7: a vertical preset unpins the sidebar; every other preset leaves Pin sidebar alone', () => {
  check(fc.property(fc.constantFrom(...layout.PRESETS, 'saved'), (preset) => {
    assert.equal(layout.presetSidebarPinned(preset), preset === 'vertical-left' || preset === 'vertical-right' ? false : null);
  }), 30);
});

test('825109788: a sidebar docked at the right detaches a dragged tab only towards the page on its left', () => {
  const n = fc.integer({ min: 0, max: 3000 });
  check(fc.property(n, fc.integer({ min: 40, max: 600 }), fc.boolean(), (left, width, atRight) => {
    const band = drag.sidebarBand({ left, top: 0, right: left + width, bottom: 900 }, atRight);
    if (atRight) assert.deepEqual([band.left, band.right], [left, Infinity]);
    else assert.deepEqual([band.left, band.right], [-Infinity, left + width]);
  }));
});

test('b835aecde: an image that cannot be decoded never keeps the chrome from settling', async () => {
  globalThis.document = { fonts: { ready: Promise.resolve() } };
  globalThis.requestAnimationFrame = (cb) => setTimeout(cb, 0);
  await fc.assert(fc.asyncProperty(fc.array(fc.boolean(), { maxLength: 6 }), async (broken) => {
    const imgs = broken.map((bad) => ({ getAttribute: () => 'data:x', decode: () => (bad ? Promise.reject(new Error('EncodingError')) : Promise.resolve()) }));
    const root = { getBoundingClientRect() {}, querySelectorAll: () => imgs };
    await handshake.settleChrome(root, () => {});
  }), { numRuns: 30 });
});
