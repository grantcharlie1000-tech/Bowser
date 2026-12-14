// --- hover layer ---
// The hover view (?view=hover): tooltips, the tab hover card and the island menu, drawn in the
// no-activate hover popup. Rust posts content with a token; the view renders it, measures it and
// replies with its size. Page text is written with textContent only; favicons are validated data:
// URIs. Stable class names: .bw-tooltip, .bw-card, .bw-island-menu. The card lists no other tabs.
import { el, icon } from './dom';
import { LINUX } from './platform';
import {
  MAX_ISLAND_NAME,
  onInbound,
  send,
  sendHoverAct,
  sendPopupSize,
  sendSuggestPick, // --- omnibox suggest ---
  type HoverActFields,
  type HoverCardMsg,
  type HoverIslandMsg,
  type HoverMsg,
  type HoverRowMsg,
  type SuggestItem,
  type SuggestMsg,
} from './protocol';
import { suggestAction, suggestBadge, suggestEmphasis, suggestGlyph, suggestNeedle } from './suggest-logic'; // --- omnibox suggest ---
import { applyTheme } from './view';
import { guardRow, guardTitle, RevealedRows, rowKey, SHOW_LABEL } from './spoiler-guard'; // --- spoiler guard ---

type Act = (fields: HoverActFields) => void;

function favicon(uri: string, className: string): HTMLElement {
  if (uri === '') {
    // No cached favicon: the family's globe glyph (never a bare bullet).
    const glyph = el('span', `${className} is-empty`);
    glyph.setAttribute('aria-hidden', 'true');
    glyph.append(icon('workspace-globe'));
    return glyph;
  }
  const img = el('img', className);
  img.alt = '';
  img.draggable = false;
  img.src = uri;
  return img;
}

/** The island menu's member rows and its "+N more" line. */
function rowList(rows: readonly HoverRowMsg[], more: number, act: Act): HTMLElement[] {
  const prefix = 'bw-island';
  const out: HTMLElement[] = [];
  if (rows.length > 0) {
    const list = el('div', `${prefix}-rows`);
    list.setAttribute('role', 'list');
    rows.forEach((row, index) => {
      const button = el('button', `${prefix}-row`);
      button.type = 'button';
      button.setAttribute('role', 'listitem');
      button.classList.toggle('is-active', row.active);
      const title = el('span', `${prefix}-row-title`);
      title.dir = 'auto';
      title.textContent = guardTitle(row.title); // --- spoiler guard ---
      button.append(favicon(row.fav, `${prefix}-row-fav`), title);
      button.addEventListener('click', () => act({ a: 'row', n: index }));
      list.append(button);
    });
    out.push(list);
  }
  if (more > 0) {
    const line = el('div', `${prefix}-more`);
    line.textContent = `+${more} more`;
    out.push(line);
  }
  return out;
}

function renderTooltip(text: string): HTMLElement {
  const tip = el('div', 'bw-tooltip');
  tip.setAttribute('role', 'tooltip');
  tip.dir = 'auto';
  tip.textContent = guardTitle(text); // --- spoiler guard ---
  return tip;
}

/** "41 MB", or "1.2 GB" from 1000 MB up. */
export function memoryText(mb: number): string {
  return mb >= 1000 ? `${(mb / 1024).toFixed(1)} GB` : `${mb} MB`;
}

function renderCard(msg: HoverCardMsg): HTMLElement {
  const card = el('div', 'bw-card');
  const text = el('div', 'bw-card-text');
  const title = el('div', 'bw-card-title');
  title.dir = 'auto';
  title.textContent = guardTitle(msg.title); // --- spoiler guard ---
  text.append(title);
  if (msg.host !== '' || msg.sleeping || msg.mem !== undefined) {
    const meta = el('div', 'bw-card-meta');
    if (msg.host !== '') {
      const host = el('span', 'bw-card-host');
      host.dir = 'auto';
      host.textContent = msg.host;
      meta.append(host);
    }
    if (msg.sleeping) {
      const badge = el('span', 'bw-card-badge');
      badge.textContent = 'Sleeping';
      meta.append(badge);
    }
    // --- tab options --- "Show memory use in tab previews".
    if (msg.mem !== undefined) {
      const memory = el('span', 'bw-card-badge bw-card-memory');
      memory.textContent = LINUX ? `Process · ${memoryText(msg.mem)}` : memoryText(msg.mem);
      if (LINUX) {
        memory.setAttribute('role', 'status');
        memory.setAttribute('aria-label', `Web process memory ${memoryText(msg.mem)}`);
      }
      meta.append(memory);
    }
    // --- end tab options ---
    text.append(meta);
  }
  const head = el('div', 'bw-card-head');
  head.append(favicon(msg.fav, 'bw-card-fav'), text);
  card.append(head);
  // --- tab options --- "Show a thumbnail in tab previews": an awake tab always has a preview (its
  // capture, or a placeholder with its icon until it has been on screen); a sleeping tab never has one.
  if (!msg.sleeping) {
    if (msg.thumb !== undefined) {
      const thumb = el('img', 'bw-card-thumb');
      thumb.alt = '';
      thumb.draggable = false;
      thumb.src = msg.thumb;
      card.append(thumb);
    } else if (msg.preview === true) {
      const frame = el('div', 'bw-card-thumb is-placeholder');
      frame.setAttribute('aria-hidden', 'true');
      frame.append(favicon(msg.fav, 'bw-card-thumb-fav'));
      card.append(frame);
    }
  }
  // --- end tab options ---
  // The card describes the hovered tab only: no rows of other tabs (they read as stray links).
  return card;
}

// --- omnibox suggest ---
/** `text` as a span of `className`, with the match of `needle` (if any) wrapped in <mark>. Text only. */
function matchedText(className: string, text: string, needle: string): HTMLElement {
  const span = el('span', className);
  span.dir = 'auto';
  const hit = suggestEmphasis(text, needle);
  if (!hit) {
    span.textContent = text;
    return span;
  }
  const mark = el('mark', 'bw-suggest-match');
  mark.textContent = text.slice(hit[0], hit[1]);
  span.append(document.createTextNode(text.slice(0, hit[0])), mark, document.createTextNode(text.slice(hit[1])));
  return span;
}

/** Moves the dropdown's selection to row `sel`: the row's state and the indicator layer under it. */
function selectSuggestRow(list: HTMLElement, sel: number): void {
  list.querySelectorAll('.bw-suggest-row').forEach((row, index) => {
    row.setAttribute('aria-selected', String(index === sel));
  });
  list.style.setProperty('--suggest-sel', String(sel));
}

/** Rows the user revealed in this dropdown view (session only, never stored). */
const revealedRows = new RevealedRows(); // --- spoiler guard ---

/**
 * One suggestion row. A row that reads as a spoiler (src/spoiler-guard.ts) keeps its place and its
 * keyboard behaviour but shows the mask label and the host only, with a "Show" button that reveals
 * this one row; picking it (click or Enter in the toolbar) still navigates.
 */
function buildSuggestRow(msg: SuggestMsg, item: SuggestItem, index: number, needle: string, list: HTMLElement): HTMLElement {
  const key = rowKey(item.k, item.text, item.title, item.url);
  const guarded = guardRow({ title: item.title, text: item.text, url: item.url }, revealedRows.has(key), undefined, msg.q);
  const row = el('div', 'bw-suggest-row');
  row.setAttribute('role', 'option');
  row.dataset.kind = item.k;
  if (guarded.masked) row.dataset.spoiler = 'hidden';
  const lead = el('span', 'bw-suggest-lead');
  lead.setAttribute('aria-hidden', 'true');
  lead.append(item.fav !== '' ? favicon(item.fav, 'bw-suggest-fav') : icon(suggestGlyph(item.k)));
  const text = el('span', 'bw-suggest-text');
  if (guarded.masked) {
    text.append(plainText('bw-suggest-title', guarded.title));
    if (guarded.url !== '') text.append(plainText('bw-suggest-url', guarded.url));
  } else {
    const title = item.title !== '' ? item.title : item.text;
    text.append(matchedText('bw-suggest-title', title, needle));
    const badge = suggestBadge(item.k, item.fav !== '', item.bd === true);
    if (badge) text.append(icon(badge.icon, { size: 12, fine: true, label: badge.label, className: 'bw-suggest-mark' }));
    if (item.url !== '' && item.url !== title) text.append(matchedText('bw-suggest-url', item.url, needle));
  }
  row.append(lead, text);
  if (guarded.masked) {
    const show = el('button', 'bw-suggest-show');
    show.type = 'button';
    show.tabIndex = -1;
    show.textContent = SHOW_LABEL;
    show.setAttribute('aria-label', 'Show this hidden suggestion');
    // Revealing is not picking: the press stays out of the row, and the keyboard stays in the omnibox.
    show.addEventListener('pointerdown', (ev) => { ev.preventDefault(); ev.stopPropagation(); });
    show.addEventListener('click', (ev) => {
      ev.stopPropagation();
      revealedRows.add(key);
      const next = buildSuggestRow(msg, item, index, needle, list);
      row.replaceWith(next);
      selectSuggestRow(list, Number(list.style.getPropertyValue('--suggest-sel') || msg.sel));
    });
    row.append(show);
  }
  const action = suggestAction(item.k);
  if (action !== '') {
    const tag = el('span', 'bw-suggest-action');
    tag.textContent = action;
    row.append(tag);
  }
  // The Enter keycap, shown on the selected row only (decorative: the row is aria-selected).
  const keycap = el('span', 'bw-suggest-key');
  keycap.setAttribute('aria-hidden', 'true');
  keycap.append(icon('enter', { size: 12, fine: true }));
  row.append(keycap);
  // A press must not move the keyboard away from the omnibox.
  row.addEventListener('pointerdown', (ev) => { ev.preventDefault(); });
  row.addEventListener('click', () => { sendSuggestPick(msg.seq, index); });
  return row;
}

function plainText(className: string, text: string): HTMLElement {
  const span = el('span', className);
  span.dir = 'auto';
  span.textContent = text;
  return span;
}

/**
 * The omnibox dropdown: one row per suggestion. Rows never take focus; the toolbar keeps the
 * keyboard. Markup: .bw-suggest[role=listbox] > .bw-suggest-row[role=option][aria-selected]
 * [data-kind] > .bw-suggest-lead (favicon or glyph), .bw-suggest-text > .bw-suggest-title +
 * svg.bw-suggest-mark (a bookmark with a favicon) + .bw-suggest-url (title and address may each hold
 * one mark.bw-suggest-match), .bw-suggest-show (a hidden spoiler row only), .bw-suggest-action, .bw-suggest-key; then one .bw-suggest-sel, the
 * selection indicator, after the rows.
 */
function renderSuggest(msg: SuggestMsg): HTMLElement {
  const list = el('div', 'bw-suggest');
  list.setAttribute('role', 'listbox');
  list.setAttribute('aria-label', 'Suggestions');
  list.style.width = `${msg.w}px`;
  const needle = suggestNeedle(msg.q);
  msg.items.forEach((item, index) => { list.append(buildSuggestRow(msg, item, index, needle, list)); });
  const indicator = el('span', 'bw-suggest-sel');
  indicator.setAttribute('aria-hidden', 'true');
  list.append(indicator);
  selectSuggestRow(list, msg.sel);
  return list;
}
// --- end omnibox suggest ---

/** The island menu's DOM. The name field is built once and kept while the menu refreshes. */
interface IslandView {
  readonly menu: HTMLElement;
  readonly field: HTMLElement;
  readonly input: HTMLInputElement;
  /** The name as Rust last stored it; the draft is compared with it. */
  committed: string;
}

function buildIsland(msg: HoverIslandMsg, act: Act): IslandView {
  const menu = el('div', 'bw-island-menu');
  const field = el('div', 'bw-island-field');
  const input = el('input', 'bw-island-name');
  input.type = 'text';
  input.spellcheck = false;
  input.autocomplete = 'off';
  input.dir = 'auto';
  input.maxLength = MAX_ISLAND_NAME;
  input.setAttribute('aria-label', 'Group name');
  input.value = msg.name;
  const clear = el('button', 'bw-island-clear');
  clear.type = 'button';
  clear.tabIndex = -1;
  clear.setAttribute('aria-label', 'Clear name');
  clear.append(icon('close'));
  field.append(input, clear);
  menu.append(field);
  const view: IslandView = { menu, field, input, committed: msg.name };

  const syncClear = (): void => { field.classList.toggle('is-empty', input.value === ''); };
  const commit = (): void => {
    if (input.value === view.committed) return;
    view.committed = input.value;
    act({ a: 'name', text: input.value });
  };
  syncClear();
  // The popup never activates on its own: the field asks Rust for the keyboard when clicked.
  input.addEventListener('pointerdown', () => act({ a: 'focus' }));
  input.addEventListener('input', syncClear);
  // Leaving the field for a control of this menu (a swatch, a member row, Close) commits at that
  // control's click instead (below). Committing here, on the press, made Rust redraw the menu between
  // the press and the release, so the control under the pointer was replaced and the click was lost:
  // the first colour picked after typing a name did nothing.
  input.addEventListener('blur', (ev) => {
    const to = ev.relatedTarget;
    if (to !== null && to !== undefined && menu.contains(to as Node)) return;
    commit();
  });
  input.addEventListener('keydown', (ev) => {
    if (ev.isComposing) return;
    if (ev.key === 'Enter') {
      ev.preventDefault();
      commit();
      act({ a: 'dismiss' });
    } else if (ev.key === 'Escape') {
      ev.preventDefault();
      input.value = view.committed;
      syncClear();
      act({ a: 'dismiss' });
    }
  });
  clear.addEventListener('pointerdown', (ev) => {
    ev.preventDefault();
    input.value = '';
    syncClear();
    act({ a: 'focus' });
    input.focus();
  });
  menu.addEventListener('click', (ev) => {
    // Every other control commits a changed draft first, as the native menu does on close.
    if (ev.target instanceof Element && !field.contains(ev.target)) commit();
  }, true);
  return view;
}

/** Rebuilds everything after the name field; the field (and any draft in it) stays. */
function fillIsland(view: IslandView, msg: HoverIslandMsg, act: Act, keepDraft: boolean): void {
  view.input.placeholder = msg.hint;
  if (!keepDraft) {
    view.input.value = msg.name;
    view.field.classList.toggle('is-empty', msg.name === '');
  }
  view.committed = msg.name;
  while (view.field.nextSibling) view.field.nextSibling.remove();

  const swatches = el('div', 'bw-island-swatches');
  swatches.setAttribute('role', 'group');
  swatches.setAttribute('aria-label', 'Group colour');
  const swatchName = ['Theme colour', 'Red', 'Orange', 'Yellow', 'Green', 'Teal', 'Blue', 'Violet', 'Pink'];
  msg.swatches.forEach((colour, index) => {
    const button = el('button', 'bw-island-swatch');
    button.type = 'button';
    button.setAttribute('aria-label', swatchName[index] ?? `Colour ${index}`);
    button.setAttribute('aria-pressed', String(msg.slot === index));
    button.classList.toggle('is-selected', msg.slot === index);
    if (colour !== '') button.style.setProperty('--hover-swatch', colour);
    button.addEventListener('click', () => act({ a: 'swatch', n: index }));
    swatches.append(button);
  });
  const close = el('button', 'bw-island-close');
  close.type = 'button';
  close.textContent = msg.close;
  close.addEventListener('click', () => act({ a: 'close' }));
  view.menu.append(swatches, ...rowList(msg.rows, msg.more, act), close);
}

/** Builds the hover view into `root` and wires it to the host. */
export function startHover(root: HTMLElement): void {
  root.replaceChildren();
  root.className = 'bw-hover-root';
  document.body.classList.add('bw-hover-body');
  let tok = 0;
  let island: IslandView | null = null;
  let suggestSeq = -1; // --- omnibox suggest ---
  // Actions always carry the token of the content now shown.
  const act: Act = (fields) => { if (tok !== 0) sendHoverAct(tok, fields); };

  const render = (msg: HoverMsg): void => {
    tok = msg.tok;
    suggestSeq = -1; // --- omnibox suggest ---
    let content: HTMLElement;
    if (msg.kind === 'island') {
      const typing = island !== null && document.activeElement === island.input;
      if (!island || !typing) island = buildIsland(msg, act);
      fillIsland(island, msg, act, typing);
      content = island.menu;
    } else {
      island = null;
      content = msg.kind === 'tooltip' ? renderTooltip(msg.text) : renderCard(msg);
    }
    document.body.dataset.hoverKind = msg.kind;
    if (root.firstElementChild !== content || root.childElementCount !== 1) root.replaceChildren(content);
    // Opened to edit ("Add tab to new group"): the name field has the keyboard as soon as Rust
    // activates the popup, with the name selected, so typing names the group and Enter keeps it.
    // Only once it is in the document: focus() on a detached field does nothing.
    if (msg.kind === 'island' && msg.edit === true && island) { island.input.focus(); island.input.select(); }
    // Layout is synchronous: the popup is hidden, so no animation frame may run before Rust shows it.
    const box = content.getBoundingClientRect();
    sendPopupSize(msg.tok, Math.max(1, Math.min(4000, Math.ceil(box.width))), Math.max(1, Math.min(4000, Math.ceil(box.height))));
  };

  // --- omnibox suggest ---
  const renderSuggestMsg = (msg: SuggestMsg): void => {
    if (msg.tok === 0 || msg.items.length === 0) return;
    // Only the list's first appearance moves; later edits swap rows in place, so typing never animates.
    const opening = suggestSeq === -1;
    tok = msg.tok;
    suggestSeq = msg.seq;
    island = null;
    const content = renderSuggest(msg);
    document.body.dataset.hoverKind = 'suggest';
    root.replaceChildren(content);
    // Measured at the pill's CSS width before the entrance class: a transform would shrink the box.
    const box = content.getBoundingClientRect();
    sendPopupSize(msg.tok, Math.max(1, Math.min(4000, Math.ceil(box.width))), Math.max(1, Math.min(4000, Math.ceil(box.height))));
    // Rust sizes the popup to the painted pill's device pixels, which can differ from w CSS px by a
    // fraction; filling the viewport keeps the side borders on the popup's (and the pill's) edges.
    // Same task as the measurement, so no frame ever paints the measuring width.
    content.style.width = '100vw';
    if (opening) content.classList.add('is-entering');
  };
  // --- end omnibox suggest ---

  onInbound((msg) => {
    switch (msg.t) {
      case 'state':
        // The owner's text size and face (html_hover.rs text_prefs): the suggestion titles keep the
        // pill's size, and tooltips and cards follow font_size as every other surface does.
        applyTheme(msg.theme, msg.solid, msg.dark, msg.fontScale, msg.uiFont);
        break;
      // --- omnibox suggest ---
      case 'suggest':
        renderSuggestMsg(msg);
        break;
      case 'suggestSel': {
        if (msg.seq !== suggestSeq) break;
        const list = root.querySelector<HTMLElement>('.bw-suggest');
        if (!list) break;
        // From the first move on, the indicator slides (83ms); a fresh list places it at once.
        list.classList.add('is-tracking');
        selectSuggestRow(list, msg.sel);
        break;
      }
      // --- end omnibox suggest ---
      case 'hover':
        render(msg);
        break;
      case 'hoverhide':
        // A draft still in the field is committed before the token goes; Rust accepts it for the
        // island it was typed for.
        if (island && island.input.value !== island.committed) act({ a: 'name', text: island.input.value });
        tok = 0;
        suggestSeq = -1; // --- omnibox suggest ---
        island = null;
        delete document.body.dataset.hoverKind;
        root.replaceChildren();
        break;
    }
  });
  send({ v: 1, t: 'ready' });
}
// --- end hover layer ---
