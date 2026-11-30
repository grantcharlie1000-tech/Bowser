// Property regressions for bridge fixes in src/protocol.ts (parsers and senders).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { bundle, check, fc, FAV, here } from './regressions-lib.mjs';

const posted = [];
globalThis.window = { chrome: { webview: { postMessage: (m) => posted.push(m), addEventListener() {} } } };
const protocol = await bundle('protocol.ts');
const { parseInbound, sendPanel, sendTool, MAX_TEXT, MAX_TOOLS, MAX_SETTINGS_SAVE, MAX_WIRE, utf8Bytes } = protocol;
const hover = JSON.parse(readFileSync(join(here, 'fixtures', 'hover-messages.json'), 'utf8'));
const take = () => posted.splice(0, posted.length);

const tabItem = fc.record({
  title: fc.string({ maxLength: 40 }),
  loading: fc.boolean(), pinned: fc.boolean(), muted: fc.boolean(), private: fc.boolean(), fav: fc.boolean(),
  marker: fc.integer({ min: -1, max: 7 }),
});
const tabsMessage = fc.uniqueArray(fc.integer({ min: 0, max: 0xffffffff }), { maxLength: 12 }).chain((ids) =>
  fc.tuple(fc.constant(ids), fc.array(tabItem, { minLength: ids.length, maxLength: ids.length }), fc.integer({ min: 0, max: 0xffffffff })))
  .map(([ids, items, active]) => ({ v: 1, t: 'tabs', active, items: items.map((item, i) => ({ id: ids[i], ...item, g: 0, gl: false })) }));

test('c03dc2683: every well-formed tabs and fav message carrying v:1 parses', () => {
  check(fc.property(tabsMessage, (msg) => {
    const out = parseInbound(JSON.stringify(msg));
    assert.equal(out?.t, 'tabs');
    assert.deepEqual(out.items.map((item) => item.id), msg.items.map((item) => item.id));
  }));
  check(fc.property(fc.integer({ min: 0, max: 0xffffffff }), (id) => {
    assert.equal(parseInbound({ v: 1, t: 'fav', id, uri: FAV })?.t, 'fav');
  }));
});

const HEX = /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/;
const RGB = /^rgba?\((?=[0-9,. %]*[0-9])[0-9,. %]*\)$/;
const colourish = fc.oneof(
  fc.string({ maxLength: 20 }),
  fc.stringMatching(/^#[0-9a-fA-F]{3,8}$/),
  fc.stringMatching(/^rgba?\([0-9,. %]{0,16}\)$/),
  fc.tuple(fc.constantFrom('url', 'var', 'expression', 'calc', 'attr', 'red', 'rgb'), fc.string({ maxLength: 10 })).map(([f, a]) => `${f}(${a})`),
);

test('19c5ed801: a theme colour survives parsing only when it is a hex or rgb()/rgba() colour', () => {
  check(fc.property(colourish, (colour) => {
    const state = { t: 'state', scale: 1, solid: false, dark: false, back: false, forward: false, loading: false, progress: 0, security: 'none', label: '', theme: { bg: colour } };
    const kept = parseInbound(state)?.theme.bg;
    assert.equal(kept !== undefined, colour.length <= 64 && (HEX.test(colour) || RGB.test(colour)), colour);
  }), 400);
});

test('7c84ed35a: setText of any length is kept, cut to MAX_TEXT on a code point boundary', () => {
  const text = fc.oneof(fc.string({ unit: 'binary', maxLength: 300 }), fc.string({ unit: 'grapheme', minLength: MAX_TEXT - 4, maxLength: MAX_TEXT + 40 }));
  check(fc.property(text, fc.boolean(), (value, select) => {
    const out = parseInbound({ v: 1, t: 'setText', text: value, select });
    assert.equal(out?.t, 'setText');
    assert.ok(value.startsWith(out.text));
    assert.ok(out.text.length <= MAX_TEXT && out.text.length >= Math.min(value.length, MAX_TEXT - 1));
    if (out.text.length < value.length) assert.ok(!/[\ud800-\udbff]$/.test(out.text), 'never ends on half a surrogate pair');
  }), 100);
});

const suggestRow = fc.record({ k: fc.constant('hist'), text: fc.string({ maxLength: 8 }), title: fc.string({ maxLength: 8 }), url: fc.string({ maxLength: 8 }) });
const badRow = fc.oneof(fc.constant(null), fc.constant({ k: 'nope', text: '', title: '', url: '' }), fc.record({ k: fc.constant('hist'), text: fc.constant('x'.repeat(300)), title: fc.constant(''), url: fc.constant('') }));

test('39f37711b: one invalid suggestion row drops only itself; the selection stays on its row', () => {
  const rows = fc.array(fc.oneof(suggestRow.map((row) => ({ ok: true, row })), badRow.map((row) => ({ ok: false, row }))), { minLength: 1, maxLength: 10 });
  check(fc.property(rows.chain((list) => fc.tuple(fc.constant(list), fc.nat(list.length - 1))), ([list, sel]) => {
    const out = parseInbound({ v: 1, t: 'suggest', tok: 1, seq: 1, w: 400, sel, q: '', items: list.map((entry) => entry.row) });
    const good = list.filter((entry) => entry.ok);
    if (good.length === 0) { assert.equal(out, null); return; }
    assert.equal(out?.t, 'suggest');
    assert.deepEqual(out.items.map((item) => item.text), good.map((entry) => entry.row.text));
    const expected = list[sel].ok ? list.slice(0, sel).filter((entry) => entry.ok).length : 0;
    assert.equal(out.sel, expected);
  }));
});

const word = fc.stringMatching(/^[a-z]{1,8}$/);
test('fdf0c1db6 / f1c10ac01: panel actions of hyphen-joined lower-case words reach Rust; others never do', () => {
  check(fc.property(fc.array(word, { minLength: 1, maxLength: 4 }), (words) => {
    const action = words.join('-');
    take();
    assert.equal(sendPanel('notes', { a: action }), action.length <= 24, action);
    assert.equal(take().length, action.length <= 24 ? 1 : 0);
  }));
  check(fc.property(fc.string({ maxLength: 26 }).filter((s) => !/^(?=.{1,24}$)[a-z]+(?:-[a-z]+)*$/.test(s)), (action) => {
    take();
    assert.equal(sendPanel('notes', { a: action }), false, action);
    assert.equal(take().length, 0);
  }));
});

test('a2c194cb8: a settings save may carry up to MAX_SETTINGS_SAVE characters; no wire exceeds MAX_WIRE UTF-8 bytes', () => {
  check(fc.property(fc.integer({ min: MAX_TEXT + 1, max: MAX_SETTINGS_SAVE }), (n) => {
    take();
    assert.equal(sendPanel('set', { a: 'save', text: 'k'.repeat(n) }), true);
    assert.equal(sendPanel('notes', { a: 'save', text: 'k'.repeat(n) }), false, 'other panels keep MAX_TEXT');
  }), 20);
  check(fc.property(fc.integer({ min: 1, max: 4 }), fc.integer({ min: 8000, max: MAX_SETTINGS_SAVE }), (units, n) => {
    take();
    const text = ['é', '€', '😀', 'k'][units - 1].repeat(Math.ceil(n / units));
    const sent = sendPanel('set', { a: 'save', text });
    for (const wire of take()) assert.ok(utf8Bytes(wire) <= MAX_WIRE);
    if (utf8Bytes(text) > MAX_WIRE) assert.equal(sent, false);
  }), 30);
});

test('d1bcfca50: a command button at any place up to MAX_TOOLS can run', () => {
  check(fc.property(fc.stringMatching(/^[a-z0-9:-]{1,20}$/), fc.integer({ min: 0, max: MAX_TOOLS - 1 }), fc.constantFrom('address', 'tabs'), (item, index, bar) => {
    take();
    assert.equal(sendTool(bar, item, index), true);
    assert.deepEqual(JSON.parse(take()[0]), { v: 1, t: 'tool', b: bar, k: item, i: index });
  }));
});

test('051474f5e: an island menu opened to edit says so with edit:true and nothing else', () => {
  check(fc.property(fc.oneof(fc.constant(true), fc.anything()), (edit) => {
    const out = parseInbound({ ...hover.island, edit });
    if (edit === true) assert.equal(out?.edit, true);
    else assert.equal(out, null);
  }));
  assert.equal(parseInbound(hover.island)?.edit, undefined);
});
