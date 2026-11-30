// Property regressions for address bar fixes (address-logic, the site button glyph in view.ts, sdone).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { bundle, check, fc, here } from './regressions-lib.mjs';

globalThis.window = { chrome: { webview: { postMessage() {}, addEventListener() {} } } };
const logic = await bundle('address-logic.ts');
const { siteIconFor } = await bundle('view.ts');
const { parseInbound } = await bundle('protocol.ts');
const fixture = JSON.parse(readFileSync(join(here, 'fixtures', 'address-messages.json'), 'utf8'));

const SECURITY = ['secure', 'notsecure', 'certproblem', 'internal', 'unknown', 'none'];

test('6a32ec635: the site button shows the search glyph whenever there is no site', () => {
  check(fc.property(fc.constantFrom(...SECURITY), fc.oneof(fc.constantFrom('', ' ', '\t'), fc.string({ maxLength: 12 })), (security, address) => {
    const glyph = siteIconFor(security, address);
    const noSite = security === 'none' || (address.trim() === '' && !['secure', 'notsecure', 'certproblem'].includes(security));
    assert.equal(glyph === 'search', noSite, `${security} "${address}"`);
  }));
});

test('45d603f98: keyboard focus follows "select the address on activation" and never moves an edited address', () => {
  check(fc.property(fc.boolean(), fc.boolean(), (select, edited) => {
    assert.equal(logic.keyboardFocusSelection(select, edited), edited ? 'keep' : select ? 'all' : 'end');
  }));
});

test('3943895dc: the focused field holds the full address; blur restores the condensed one; edits are kept', () => {
  const text = fc.string({ maxLength: 16 });
  check(fc.property(text, text, fc.boolean(), (shown, full, edited) => {
    const focused = logic.focusAddressText(shown, shown, full, edited);
    if (!edited && full !== '') assert.equal(focused, full, 'focus swaps in the full address');
    else assert.equal(focused, shown);
    if (!edited) assert.equal(logic.blurAddressText(focused, shown, full, false), full === '' ? shown : shown);
  }));
  check(fc.property(text, text, text, (typed, shown, full) => {
    assert.equal(logic.focusAddressText(typed, shown, full, true), typed);
    assert.equal(logic.blurAddressText(typed, shown, full, true), typed);
  }));
  // The host's `full` form travels in setText; anything but a string is refused.
  check(fc.property(fc.oneof(fc.string({ maxLength: 16 }), fc.anything()), (full) => {
    const out = parseInbound({ v: 1, t: 'setText', text: 'a', select: false, full });
    if (typeof full === 'string') assert.equal(out?.full, full);
    else if (full !== undefined) assert.equal(out, null);
  }));
});

test('0783891a5: every address flag starts as Rust sends it for default settings', () => {
  check(fc.property(fc.constantFrom(...logic.ADDR_FLAG_KEYS.filter((k) => k !== 'base')), (key) => {
    assert.equal(logic.DEFAULT_ADDR[key], fixture.addr[key], key);
  }), 30);
});

test('fd45175f2: a search picked with the mouse follows search_keep_text like Enter', () => {
  check(fc.property(fc.boolean(), fc.string({ maxLength: 16 }), (keep, text) => {
    assert.equal(logic.searchTextAfterSearch(keep, text), keep ? text : '');
  }));
  assert.deepEqual(parseInbound({ v: 1, t: 'sdone' }), { t: 'sdone' });
  check(fc.property(fc.dictionary(fc.string({ minLength: 1, maxLength: 4 }).filter((k) => k !== 'v' && k !== 't'), fc.anything(), { minKeys: 1, maxKeys: 2 }), (extra) => {
    assert.equal(parseInbound({ v: 1, t: 'sdone', ...extra }), null);
  }), 50);
});
