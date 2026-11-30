// Property regressions for tab strip and sidebar fixes (tabs-logic, tab-marks-logic, sidebar-logic, split-logic).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { bundle, check, fc } from './regressions-lib.mjs';

const tabs = await bundle('tabs-logic.ts');
const marks = await bundle('tab-marks-logic.ts');
const sidebar = await bundle('sidebar-logic.ts');
const split = await bundle('split-logic.ts');

const ids = (max = 12) => fc.uniqueArray(fc.integer({ min: 1, max: 999 }), { minLength: 1, maxLength: max });

test('7c84ed35a: the favicon cache never keeps a tab that is gone, and stays bounded', () => {
  const op = fc.record({ id: fc.integer({ min: 1, max: 30 }), live: fc.uniqueArray(fc.integer({ min: 1, max: 30 }), { maxLength: 30 }) });
  check(fc.property(fc.array(op, { maxLength: 40 }), fc.integer({ min: 1, max: 8 }), (ops, max) => {
    const favs = new Map();
    for (const { id, live } of ops) {
      const set = new Set(live);
      tabs.rememberFav(favs, id, `fav${id}`, set, max);
      for (const key of favs.keys()) assert.ok(set.has(key), `closed tab ${key} kept`);
      assert.ok(favs.size <= max);
      if (set.has(id)) assert.equal(favs.get(id), `fav${id}`);
    }
  }));
});

test('499ddfa45: a group weighs exactly what its visible tabs would weigh ungrouped', () => {
  const slot = fc.record({ id: fc.integer({ min: 1, max: 20 }), hidden: fc.boolean() });
  check(fc.property(fc.array(slot, { maxLength: 10 }), fc.integer({ min: 1, max: 20 }), (slots, active) => {
    const members = slots.map(({ id, hidden }) => ({ item: { id }, hidden }));
    const alone = slots.filter((s) => !s.hidden).reduce((sum, s) => sum + (s.id === active ? tabs.ACTIVE_WEIGHT : tabs.TAB_WEIGHT), 0);
    assert.equal(tabs.groupWeight(members, active), alone);
  }));
});

test('be7894807 / 0babb9ffe: every group gets a palette colour 0-7, chosen ids kept, automatic ones stable', () => {
  check(fc.property(fc.option(fc.integer({ min: -8, max: 7 }), { nil: undefined }), fc.integer({ min: 1, max: 1e9 }), fc.option(fc.string(), { nil: undefined }), (gcol, key, name) => {
    const index = tabs.groupColourIndex(gcol, key, name);
    assert.ok(Number.isInteger(index) && index >= 0 && index <= 7);
    if (gcol !== undefined && gcol >= 0) assert.equal(index, gcol);
    assert.equal(tabs.groupColourIndex(gcol, key, name), index);
  }));
  // Automatic groups are told apart: many names do not all fall on one colour.
  check(fc.property(fc.uniqueArray(fc.string({ minLength: 1, maxLength: 12 }), { minLength: 24, maxLength: 24 }), (names) => {
    assert.ok(new Set(names.map((name) => tabs.groupColourIndex(-1, 1, name))).size > 1);
  }), 50);
});

/** Visible order of a strip with collapsed groups, the leaderOf map a drag and a key step share, and each tab's group. */
const strip = fc.array(fc.record({ size: fc.integer({ min: 1, max: 4 }), grouped: fc.boolean(), collapsed: fc.boolean(), shown: fc.nat(3) }), { minLength: 1, maxLength: 6 }).map((runs) => {
  let next = 1;
  const visible = [];
  const leaderOf = new Map();
  const hiddenOf = new Map();
  for (const run of runs) {
    const members = Array.from({ length: run.grouped ? run.size : 1 }, () => next++);
    if (run.grouped && run.collapsed) {
      const shown = members[run.shown % members.length];
      visible.push(shown);
      leaderOf.set(shown, members[0]);
      hiddenOf.set(shown, members.filter((id) => id !== members[0] && id !== shown));
    } else visible.push(...members);
  }
  return { visible, leaderOf, hiddenOf };
});

test('be7894807: a drop never lands between the hidden members of a collapsed group', () => {
  check(fc.property(strip.chain((s) => fc.tuple(fc.constant(s), fc.nat(s.visible.length))), ([{ visible, leaderOf, hiddenOf }, dest]) => {
    const before = tabs.beforeSlotId(visible, dest, leaderOf);
    const hidden = [...hiddenOf.values()].flat();
    assert.ok(!hidden.includes(before) || before === 0);
    if (dest < visible.length) assert.equal(before, leaderOf.get(visible[dest]) ?? visible[dest]);
    else assert.equal(before, 0);
  }));
});

test('d6aec97af: a keyboard step lands where a drag to the same slot lands', () => {
  check(fc.property(strip.chain((s) => fc.tuple(fc.constant(s), fc.nat(s.visible.length - 1), fc.constantFrom(-1, 1))), ([{ visible, leaderOf }, at, dir]) => {
    const step = tabs.stepMoveBefore(visible, at, dir, leaderOf);
    const dest = at + dir;
    if (dest < 0 || dest >= visible.length) { assert.equal(step, null); return; }
    const others = visible.filter((_, i) => i !== at);
    assert.equal(step, tabs.beforeSlotId(others, dest, leaderOf));
  }));
});

test('45d603f98: with "include the active tab" off, the active tab never joins a selection', () => {
  const click = fc.record({ ctrl: fc.boolean(), shift: fc.boolean() });
  check(fc.property(ids(), fc.array(click, { minLength: 1, maxLength: 8 }), fc.array(fc.nat(), { minLength: 8, maxLength: 8 }), fc.nat(), (order, clicks, picks, a) => {
    const active = order[a % order.length];
    let selected = [];
    let anchor = active;
    clicks.forEach((c, i) => {
      const id = order[picks[i] % order.length];
      const result = marks.clickSelection(selected, order, anchor, active, id, c, false);
      selected = result.selected;
      anchor = result.anchor;
      assert.ok(!selected.includes(active), `active ${active} in ${selected}`);
    });
  }));
});

test('11838c49f: the joined panes of a split keep every mark of their own', () => {
  const item = (id) => fc.record({
    title: fc.string({ maxLength: 4 }), unread: fc.option(fc.constant(true), { nil: undefined }), notify: fc.option(fc.integer({ min: 1, max: 999 }), { nil: undefined }),
    asleep: fc.option(fc.constant(true), { nil: undefined }), pct: fc.option(fc.integer({ min: 0, max: 100 }), { nil: undefined }),
    rl: fc.option(fc.integer({ min: 0, max: 600 }), { nil: undefined }), idle: fc.option(fc.constant(true), { nil: undefined }),
  }).map((m) => {
    const out = { id, loading: false, pinned: false, muted: false, private: false, marker: -1, g: 0, gl: false, fav: false };
    for (const [k, v] of Object.entries(m)) if (v !== undefined) out[k] = v;
    return out;
  });
  const layout = fc.integer({ min: 2, max: 4 }).chain((panes) => fc.integer({ min: 0, max: 3 }).chain((extra) => {
    const all = Array.from({ length: panes + extra }, (_, i) => i + 1);
    return fc.tuple(fc.tuple(...all.map(item)), fc.shuffledSubarray(all, { minLength: panes, maxLength: panes }));
  }));
  check(fc.property(layout, ([items, order]) => {
    const pair = { l: order[0], r: order[order.length - 1], shown: true, ...(order.length > 2 ? { panes: order.map((id) => ({ id })) } : {}) };
    const out = split.pairOrder(items, pair);
    for (const id of order.slice(1)) {
      const before = items.find((x) => x.id === id);
      const after = out.find((x) => x.id === id);
      for (const key of ['title', 'unread', 'notify', 'asleep', 'pct', 'rl', 'idle']) assert.equal(after[key], before[key], `${key} of pane ${id}`);
    }
  }));
});

test('05541ae3f: a closed focused tab hands the keyboard to the next live tab, else the one before', () => {
  check(fc.property(ids(), fc.nat(), fc.array(fc.boolean(), { minLength: 12, maxLength: 12 }), (order, f, alive) => {
    const focused = order[f % order.length];
    const live = new Set(order.filter((id, i) => id !== focused && alive[i]));
    const heir = tabs.focusHeir(order, focused, live);
    const at = order.indexOf(focused);
    const expected = order.slice(at + 1).find((id) => live.has(id)) ?? order.slice(0, at).reverse().find((id) => live.has(id)) ?? 0;
    assert.equal(heir, expected);
    assert.ok(heir === 0 || live.has(heir));
    assert.equal(tabs.focusHeir(order, focused, new Set([...live, focused])), 0, 'a tab that did not close keeps the keyboard');
  }));
});

test('3f20b2c85: a render that leaves the active tab and its place alone does not re-reveal it', () => {
  const item = fc.record({ id: fc.integer({ min: 1, max: 50 }), title: fc.string({ maxLength: 4 }) });
  check(fc.property(fc.uniqueArray(item, { selector: (x) => x.id, minLength: 1, maxLength: 10 }), fc.nat(), fc.array(fc.string({ maxLength: 4 }), { minLength: 10, maxLength: 10 }), (items, a, titles) => {
    const active = items[a % items.length].id;
    const retitled = items.map((x, i) => ({ ...x, title: titles[i] }));
    assert.equal(tabs.revealKey(retitled, active), tabs.revealKey(items, active));
    const moved = [...items].reverse();
    if (moved.findIndex((x) => x.id === active) !== items.findIndex((x) => x.id === active)) assert.notEqual(tabs.revealKey(moved, active), tabs.revealKey(items, active));
  }));
});

test('63cf09f88: any wheel movement over the strip scrolls it, sideways first', () => {
  const delta = fc.integer({ min: -500, max: 500 });
  check(fc.property(delta, delta, fc.boolean(), (dx, dy, shift) => {
    const out = tabs.scrollDeltaForWheel(dx, dy, shift);
    assert.equal(out, dx !== 0 ? dx : dy);
  }));
});

test('2c6ce68d6: sidebar rows and tiles move by keyboard exactly as a drag to the next slot', () => {
  check(fc.property(ids(), fc.nat(), fc.constantFrom(-1, 1), fc.boolean(), fc.integer({ min: 0, max: 999 }), (order, a, dir, pinned, firstUnpinned) => {
    const at = a % order.length;
    const out = sidebar.keyboardMoveBefore(order, at, dir, pinned, firstUnpinned);
    const destination = at + dir;
    if (destination < 0 || destination >= order.length) { assert.equal(out, null); return; }
    const others = order.filter((_, i) => i !== at);
    assert.equal(out, pinned ? sidebar.pinnedBeforeId(others, destination, firstUnpinned) : (others[destination] ?? 0));
  }));
  const key = fc.constantFrom('ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'ArrowLeft', 'Home', 'a');
  check(fc.property(key, fc.boolean(), fc.boolean(), fc.boolean(), (k, ctrl, shift, alt) => {
    const dir = sidebar.keyboardMoveDir(k, ctrl, shift, alt);
    const chord = ctrl && shift && !alt;
    assert.equal(dir, !chord ? 0 : k === 'ArrowUp' || k === 'PageUp' ? -1 : k === 'ArrowDown' || k === 'PageDown' ? 1 : 0);
    const strip = tabs.moveChordDir(k, ctrl, shift, alt);
    assert.equal(strip, !chord ? 0 : k === 'ArrowLeft' || k === 'PageUp' ? -1 : k === 'PageDown' ? 1 : 0, 'Page Up/Down reorders on the strip too');
  }));
});

test('825109788: drag points keep their sign, so a page left of or above the view gets the drop', () => {
  check(fc.property(fc.double({ min: -20000, max: 20000, noNaN: true }), fc.double({ min: -20000, max: 20000, noNaN: true }), (x, y) => {
    const p = split.wirePoint(x, y);
    for (const [v, w] of [[x, p.x], [y, p.y]]) {
      assert.ok(Number.isInteger(w) && w >= -16384 && w <= 16384);
      if (Math.round(v) !== 0) assert.equal(Math.sign(w), Math.sign(v));
    }
  }));
  // A strip at the bottom (or a sidebar at the right) is left towards the page, which lies above it (or left of it).
  const edge = fc.integer({ min: 0, max: 2000 });
  check(fc.property(edge, fc.integer({ min: 20, max: 200 }), fc.integer({ min: -3000, max: 3000 }), fc.boolean(), (top, size, at, far) => {
    const box = { top, bottom: top + size, left: top, right: top + size };
    const towardsPage = far ? at < top - split.DRAG_OUT_PX : at > top + size + split.DRAG_OUT_PX;
    assert.equal(split.overPage(at, box, far), towardsPage);
    assert.equal(split.overPageBeside(at, box, far), towardsPage);
  }));
});
