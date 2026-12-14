// Site information page in the popup host (`{t:"siteinfo"}`). Styles: styles/siteinfo.css.
//
// Markup contract:
//   .popup-page.bw-siteinfo                         page root (child of #app.popup-pages)
//     .bw-siteinfo-header[data-security] > svg, .bw-siteinfo-title > .bw-siteinfo-host + .bw-siteinfo-summary
//     .bw-siteinfo-notice                            "a request was blocked" (only when one was)
//     .bw-section-header
//     .bw-siteinfo-empty.bw-siteinfo-private         private tab: note in place of the permission rows
//     .bw-siteinfo-row[data-k] > svg, .bw-siteinfo-text > .bw-siteinfo-label (+ .bw-siteinfo-meta),
//         control (.bw-segmented[role=radiogroup] > button[role=radio][aria-checked] | .bw-toggle | .bw-button)
//         (private tab, .bw-siteinfo.is-private: the blocker row has no toggle and reads "Always on")
//     .bw-separator
//     .bw-siteinfo-footer > .bw-button (reset), .bw-siteinfo-policy
// Controls send `act` (the popup stays open) and Rust answers with a refreshed page.
import { LINUX } from './platform';
import { icon, type IconName } from './icons';
import { sendPopupAct, sendPopupDismiss, sendPopupSize, type Security } from './protocol';
import {
  ACT_BLOCKER, ACT_CLEAR_COOKIES, ACT_NOTICES, ACT_RESET, ACT_ZOOM_RESET, CHOICES, CHOICE_LABEL, PRIVATE_SITE_NOTE, SHIELD_LEVELS, SHIELD_LEVEL_LABELS,
  blockedNoticeText, blockerText, cookieText, noticesText, validSiteInfoPayload, type PermissionKey, type SiteInfoMessage,
} from './siteinfo-logic';
import type { PageView } from './palette';
import { isZoomed, zoomText } from './zoom-logic';

export const SITEINFO_WIDTH = 320;

const SECURITY_ICON: Readonly<Record<Security, IconName>> = {
  secure: 'lock', notsecure: 'unlock', certproblem: 'warning', internal: 'info', unknown: 'info', none: 'info',
};
const PERMISSION_ICON: Readonly<Record<PermissionKey, IconName>> = {
  camera: 'camera', mic: 'mic', location: 'location', notifications: 'bell', popups: 'external',
};

function el<K extends keyof HTMLElementTagNameMap>(tag: K, className: string, text?: string): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function button(className: string, label: string, focusKey: string): HTMLButtonElement {
  const node = el('button', className, label);
  node.type = 'button';
  node.dataset.focus = focusKey;
  return node;
}

/** Keys that move between the options of a radio group, and the step each takes. */
const RADIO_STEP: Readonly<Record<string, 1 | -1 | 'first' | 'last'>> = {
  ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1, Home: 'first', End: 'last',
};

/** Puts the one tab stop of a radio group on `stop` (or, with none given, on its checked option or
 * else its first enabled one), so Tab enters and leaves the group in one step. */
function setRadioStop(group: HTMLElement, stop?: HTMLButtonElement): void {
  const options = Array.from(group.querySelectorAll('button'));
  const target = stop
    ?? options.find((o) => o.getAttribute('aria-checked') === 'true' && !o.disabled)
    ?? options.find((o) => !o.disabled);
  for (const option of options) option.tabIndex = option === target ? 0 : -1;
}

/** The radio-group keyboard model (WAI-ARIA APG): one tab stop; the arrow keys (wrapping), Home and
 * End move focus between the enabled options, and the tab stop follows focus. Space or Enter picks
 * the focused option (a click), because a pick sends an act and waits for Rust's refreshed page. */
function radioKeys(group: HTMLElement): void {
  setRadioStop(group);
  group.addEventListener('keydown', (event) => {
    const step = RADIO_STEP[event.key];
    if (step === undefined) return;
    const options = Array.from(group.querySelectorAll('button')).filter((o) => !o.disabled);
    if (options.length === 0) return;
    event.preventDefault();
    const last = options.length - 1;
    const at = options.indexOf(document.activeElement as HTMLButtonElement);
    const next = step === 'first' ? options[0]
      : step === 'last' ? options[last]
      : at < 0 ? options[step === 1 ? 0 : last]
      : options[(at + step + options.length) % options.length];
    if (!next) return;
    setRadioStop(group, next);
    next.focus();
  });
  group.addEventListener('focusin', (event) => {
    if (event.target instanceof HTMLButtonElement && group.contains(event.target)) setRadioStop(group, event.target);
  });
}

export function createSiteInfoView(root: HTMLElement): PageView {
  let message: SiteInfoMessage | null = null;
  let closed = true;
  let lastSize = '';
  // Rust clamps the popup to the work area; past that the page scrolls (bw-scroll) instead of hiding
  // its last rows, and the reported height stays the content's own (scrollHeight, not the cap).
  const page = el('div', 'popup-page bw-siteinfo bw-scroll');
  page.setAttribute('role', 'dialog');
  page.tabIndex = -1;

  const act = (id: number, n: number, control: HTMLElement): void => {
    if (!message || closed) return;
    // Rust re-sends the page; until then the controls show the request and take no more input.
    page.setAttribute('aria-busy', 'true');
    control.classList.add('is-pending');
    sendPopupAct(message.tok, id, n);
    // A dropped action (stale page) must not leave the controls locked.
    const tok = message.tok;
    setTimeout(() => {
      if (message?.tok === tok && page.getAttribute('aria-busy') === 'true') {
        page.removeAttribute('aria-busy');
        control.classList.remove('is-pending');
      }
    }, 4000);
  };

  const measure = (): void => {
    if (!message) return;
    const tok = message.tok;
    requestAnimationFrame(() => {
      if (!message || message.tok !== tok || closed) return;
      const height = Math.max(1, page.scrollHeight + page.offsetHeight - page.clientHeight);
      const key = `${tok}:${height}`;
      if (key === lastSize) return;
      lastSize = key;
      sendPopupSize(tok, SITEINFO_WIDTH, height);
    });
  };

  const row = (glyph: IconName, label: string, meta: string | null, control: HTMLElement | null, key: string): HTMLElement => {
    const node = el('div', 'bw-siteinfo-row');
    node.dataset.k = key;
    const text = el('div', 'bw-siteinfo-text');
    text.append(el('span', 'bw-siteinfo-label', label));
    if (meta) text.append(el('span', 'bw-siteinfo-meta', meta));
    node.append(icon(glyph), text);
    if (control) node.append(control);
    return node;
  };

  const draw = (msg: SiteInfoMessage): void => {
    const busy = (): boolean => page.getAttribute('aria-busy') === 'true';
    const focused = document.activeElement instanceof HTMLElement ? document.activeElement.dataset.focus : undefined;
    page.removeAttribute('aria-busy');
    page.setAttribute('aria-label', `Site information for ${msg.host}`);
    const nodes: HTMLElement[] = [];
    const priv = msg.private === true;
    page.classList.toggle('is-private', priv);

    const header = el('div', 'bw-siteinfo-header');
    header.dataset.security = msg.security;
    const title = el('div', 'bw-siteinfo-title');
    const host = el('span', 'bw-siteinfo-host', msg.host);
    host.dir = 'auto';
    title.append(host, el('span', 'bw-siteinfo-summary', msg.summary));
    header.append(icon(SECURITY_ICON[msg.security]), title);
    nodes.push(header);

    if (msg.blockedHere) {
      const notice = el('div', 'bw-siteinfo-notice');
      notice.setAttribute('role', 'status');
      notice.append(icon('shield'), el('span', '', blockedNoticeText(priv)));
      nodes.push(notice);
    }

    nodes.push(el('h2', 'bw-section-header', 'Permissions'));
    // A private tab blocks every request and saves no choice: a note replaces the rows (Rust
    // declares no permission act for the page, so rows could not be used anyway).
    if (priv) {
      nodes.push(el('p', 'bw-siteinfo-empty bw-siteinfo-private', PRIVATE_SITE_NOTE));
    } else if (msg.perms.length === 0) {
      nodes.push(el('p', 'bw-siteinfo-empty', 'Permissions apply to http and https pages.'));
    }
    for (const perm of priv ? [] : msg.perms) {
      const group = el('div', 'bw-segmented');
      group.setAttribute('role', 'radiogroup');
      group.setAttribute('aria-label', perm.label);
      CHOICES.forEach((choice, n) => {
        const option = button('', CHOICE_LABEL[choice], `perm-${perm.k}-${choice}`);
        option.setAttribute('role', 'radio');
        option.setAttribute('aria-checked', String(perm.state === choice));
        if (choice === 'default') option.setAttribute('aria-description', 'Blocked: Bowser never asks');
        option.addEventListener('click', () => {
          if (busy() || perm.state === choice) return;
          for (const other of Array.from(group.querySelectorAll('button'))) other.setAttribute('aria-checked', String(other === option));
          act(perm.id, n, option);
        });
        group.append(option);
      });
      radioKeys(group);
      nodes.push(row(PERMISSION_ICON[perm.k], perm.label, null, group, perm.k));
    }

    nodes.push(el('div', 'bw-separator'));
    let clear: HTMLButtonElement | null = null;
    if (msg.cookies.clear) {
      clear = button('bw-button is-subtle', 'Clear', 'cookies');
      clear.setAttribute('aria-label', 'Clear cookies for this site');
      const target = clear;
      clear.addEventListener('click', () => { if (!busy()) act(ACT_CLEAR_COOKIES, 0, target); });
    }
    nodes.push(row('cookie', 'Cookies', cookieText(msg.cookies), clear, 'cookies'));

    // Private tab: the blocker is always on and Rust declares no blocker act, so the row is plain
    // text ("Always on") with no choice that could change and then sit pending. A normal tab
    // chooses a level for this site; choosing the one in force does nothing.
    let levels: HTMLElement | null = null;
    if (!priv) {
      const group = el('div', 'bw-segmented bw-siteinfo-levels');
      group.setAttribute('role', 'radiogroup');
      group.setAttribute('aria-label', 'Blocking on this site');
      SHIELD_LEVELS.forEach((level, n) => {
        const option = button('', level === 'ads' ? 'Trackers + ads' : SHIELD_LEVEL_LABELS[level], `blocker-${level}`);
        option.setAttribute('aria-label', SHIELD_LEVEL_LABELS[level]);
        option.setAttribute('role', 'radio');
        option.setAttribute('aria-checked', String(msg.blocker.level === level));
        option.disabled = msg.blocker.state === 'unavailable';
        option.addEventListener('click', () => {
          if (busy() || msg.blocker.level === level) return;
          for (const other of Array.from(group.querySelectorAll('button'))) other.setAttribute('aria-checked', String(other === option));
          act(ACT_BLOCKER, n, option);
        });
        group.append(option);
      });
      radioKeys(group);
      levels = group;
    }
    const blockerRow = row('shield', 'Blocking', blockerText(msg.blocker, priv), levels, 'blocker');
    blockerRow.classList.toggle('is-wide', levels !== null);
    nodes.push(blockerRow);
    if (!priv && msg.blocker.state !== 'unavailable') {
      // Cookie notices on this site: a switch for the wanted state, hidden or shown.
      const notices = button('bw-toggle', '', 'notices');
      notices.setAttribute('role', 'switch');
      notices.setAttribute('aria-label', 'Hide cookie notices on this site');
      notices.setAttribute('aria-checked', String(msg.blocker.notices));
      notices.addEventListener('click', () => {
        if (busy()) return;
        const on = notices.getAttribute('aria-checked') !== 'true';
        notices.setAttribute('aria-checked', String(on));
        act(ACT_NOTICES, on ? 1 : 0, notices);
      });
      nodes.push(row('cookie', 'Cookie notices', noticesText(msg.blocker), notices, 'notices'));
    }
    nodes.push(row('eye', 'Tracking prevention', msg.tracking === '' ? 'Unavailable' : msg.tracking.charAt(0).toUpperCase() + msg.tracking.slice(1), null, 'tracking'));
    if (isZoomed(msg.zoom)) {
      const zoomReset = button('bw-button is-subtle', 'Reset', 'zoom');
      zoomReset.setAttribute('aria-label', 'Reset zoom to 100%');
      zoomReset.addEventListener('click', () => { if (!busy()) act(ACT_ZOOM_RESET, 0, zoomReset); });
      nodes.push(row(msg.zoom > 100 ? 'zoom-in' : 'zoom-out', 'Zoom', zoomText(msg.zoom), zoomReset, 'zoom'));
    }

    nodes.push(el('div', 'bw-separator'));
    const footer = el('div', 'bw-siteinfo-footer');
    const reset = button('bw-button', 'Reset permissions', 'reset');
    reset.prepend(icon('reset'));
    reset.disabled = !msg.reset;
    reset.addEventListener('click', () => { if (!busy()) act(ACT_RESET, 0, reset); });
    footer.append(reset, el('p', 'bw-siteinfo-policy', LINUX ? 'Bowser may ask you to confirm a request from this page. Blocked permissions stay off.' : 'Sites never get a prompt. Anything not allowed here is blocked. Links you click still open in new tabs.'));
    nodes.push(footer);

    page.replaceChildren(...nodes);
    const restore = focused ? page.querySelector<HTMLElement>(`[data-focus="${CSS.escape(focused)}"]`) : null;
    if (restore && !(restore as HTMLButtonElement).disabled) restore.focus({ preventScroll: true });
    else if (!page.contains(document.activeElement)) page.focus({ preventScroll: true });
    measure();
  };

  page.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      event.preventDefault();
      if (message && !closed) {
        closed = true;
        sendPopupDismiss(message.tok);
      }
    }
    // Keys stay on this page; the menu view listening on #app never sees them.
    event.stopPropagation();
  });
  for (const type of ['mousedown', 'mouseup', 'contextmenu'] as const) {
    page.addEventListener(type, (event) => {
      if (type === 'contextmenu') event.preventDefault();
      event.stopPropagation();
    });
  }

  return {
    show(raw: unknown): boolean {
      if (!validSiteInfoPayload(raw)) return false;
      const refresh = message !== null && message.tok === raw.tok && !closed;
      message = raw;
      if (!refresh) {
        closed = false;
        lastSize = '';
        root.className = 'popup-pages';
        root.removeAttribute('role');
        root.removeAttribute('aria-activedescendant');
        root.removeAttribute('aria-label');
        page.classList.remove('bw-enter', 'is-down');
        root.replaceChildren(page);
        void page.offsetWidth;
        page.classList.add('bw-enter', 'is-down');
      }
      draw(raw);
      if (!refresh) page.focus({ preventScroll: true });
      return true;
    },
  };
}
