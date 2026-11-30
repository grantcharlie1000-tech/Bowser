// Property regressions for menu and command palette fixes (menu-logic, palette-logic).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { bundle, check, fc, here } from './regressions-lib.mjs';

const menu = await bundle('menu-logic.ts');
const palette = await bundle('palette-logic.ts');

const rustFiles = (dir) => readdirSync(dir).flatMap((name) => {
  const path = join(dir, name);
  return statSync(path).isDirectory() ? rustFiles(path) : name.endsWith('.rs') ? [path] : [];
});
const rustGlyphs = [...new Set(rustFiles(join(here, '..', '..', 'src')).flatMap((file) =>
  [...readFileSync(file, 'utf8').matchAll(/\.glyph\("([a-z0-9-]+)"\)/g)].map((m) => m[1])))];

test('c0f88558b / 350ec287e: a menu row carrying any glyph Rust names is a valid menu', () => {
  assert.ok(rustGlyphs.includes('private-window'));
  check(fc.property(fc.constantFrom(...rustGlyphs), fc.integer({ min: 0, max: 0xffffffff }), (icon, id) => {
    const payload = { v: 1, t: 'menu', tok: 1, kind: 'main', entries: [{ id, label: 'Row', enabled: true, checked: false, icon }] };
    assert.equal(menu.validMenuPayload(payload), true, icon);
  }));
  assert.equal(menu.validMenuPayload({ v: 1, t: 'menu', tok: 1, kind: 'main', entries: [{ id: 1, label: 'Row', enabled: true, checked: false, icon: 'workspace-add' }] }), true);
});

const paletteItem = fc.record({
  id: fc.nat(), s: fc.constantFrom('tab', 'bookmark', 'history', 'command'),
  label: fc.oneof(fc.constant(''), fc.constant('   '), fc.string({ maxLength: 10 })), detail: fc.string({ minLength: 1, maxLength: 10 }),
});

test('ec0f9051e: an untitled tab reads New tab; no palette row is ever blank', () => {
  assert.equal(palette.rowLabel({id: 0, s: 'command', label: '', detail: ' '}), 'Untitled');
  check(fc.property(paletteItem, (item) => {
    const label = palette.rowLabel(item);
    if (item.label.trim() !== '') assert.equal(label, item.label);
    else assert.equal(label, item.s === 'tab' ? 'New tab' : (item.detail.trim() ? item.detail : 'Untitled'));
    assert.notEqual(label.trim(), '');
  }));
});

test('11c4a0303: every command label that starts with "pass" gets the key glyph', () => {
  check(fc.property(fc.string({ maxLength: 12 }), fc.constantFrom('', ' ', '  '), (rest, pad) => {
    assert.equal(palette.commandGlyph(`${pad}Pass${rest}`), 'key');
    assert.equal(palette.commandGlyph(`${pad}pass${rest}`), 'key');
  }));
});

const nick = fc.stringMatching(/^[a-z]{1,4}$/);
test('45d603f98: a nickname opens on its own only when no longer nickname still starts with the typed text', () => {
  check(fc.property(fc.uniqueArray(nick, { minLength: 1, maxLength: 6 }), fc.nat(), fc.nat(4), (nicks, n, cut) => {
    const items = nicks.map((k, id) => ({ id, s: 'bookmark', label: k, detail: '', k }));
    const full = nicks[n % nicks.length];
    const typed = full.slice(0, Math.max(1, full.length - cut));
    const hit = palette.nicknameMatch(items, typed, true, ['bookmark']);
    const longer = nicks.some((k) => k !== typed && k.startsWith(typed));
    const exact = nicks.filter((k) => k === typed);
    if (longer || exact.length !== 1) assert.equal(hit, null, `typed ${typed} of ${nicks}`);
    else assert.equal(hit?.k, typed);
  }));
});

const entries = fc.letrec((tie) => ({
  list: fc.array(tie('item'), { minLength: 1, maxLength: 4 }),
  item: fc.record({ id: fc.nat(1000), label: fc.string({ maxLength: 4 }), enabled: fc.constant(true), checked: fc.constant(false), submenu: fc.option(tie('list'), { nil: undefined, depthSize: 'small' }) }),
})).list;

test('5ea02f8cb: Escape closes one submenu level; only the top page dismisses the menu', () => {
  check(fc.property(entries, fc.array(fc.nat(3), { maxLength: 4 }), (list, path) => {
    const nav = menu.createNav(list);
    for (const step of path) {
      const page = menu.currentPage(nav);
      const index = step % page.entries.length;
      if (page.entries[index].submenu) menu.activate(nav, index);
    }
    const depth = nav.pages.length;
    for (let level = depth; level > 1; level -= 1) {
      assert.equal(menu.menuKey(nav, 'Escape', {}, 0).kind, 'page');
      assert.equal(nav.pages.length, level - 1);
    }
    assert.equal(menu.menuKey(nav, 'Escape', {}, 0).kind, 'dismiss');
  }));
});

test('41007e296: a child card lifts just enough to fit, never above the parent top', () => {
  const px = fc.integer({ min: 0, max: 2000 });
  check(fc.property(px, px, px, (rowTop, height, room) => {
    const top = menu.childTop(rowTop, height, room);
    assert.ok(top >= 0 && top <= rowTop);
    if (height <= room) assert.ok(top + height <= room, 'the whole card shows');
    if (rowTop + height <= room) assert.equal(top, rowTop, 'a card that fits stays level with its row');
  }));
});
