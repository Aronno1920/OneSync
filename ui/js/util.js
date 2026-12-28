// DOM helpers, formatting, pop-up menus, dialogs and the bridge to the engine.

import { isRightToLeft, keys, ltr, num, t } from './i18n.js';

const tauri = window.__TAURI__;
export const listen = tauri.event.listen;
export const files = tauri.dialog;
export const invoke = tauri.core.invoke;

/** Call the engine. A failure is shown to the user and gives `undefined`. */
export async function call(command, args) {
  try {
    return (await invoke(command, args)) ?? null;
  } catch (e) {
    toast(String(e), 'error');
    return undefined;
  }
}

// ---------------------------------------------------------------- elements

export function h(tag, props, ...children) {
  const el = document.createElement(tag);
  let value;
  for (const [k, v] of Object.entries(props || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'value') value = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? '' : v);
  }
  el.append(...children.flat(9).filter((c) => c !== null && c !== undefined && c !== false));
  // Paths, patterns and names have a direction of their own, whatever the one of the language.
  if (tag === 'input' && ['text', 'search'].includes(props?.type)) el.dir = 'auto';
  // A select accepts its value only once it has options.
  if (value !== undefined) el.value = value;
  return el;
}

export const $ = (id) => document.getElementById(id);

const ICONS = {
  analyze: '<circle cx="9" cy="9" r="5.250"/><path d="M13 13l4 4"/>',
  sync: '<path d="M16.300 8.200A6.600 6.600 0 0 0 4.700 6.200M3.700 11.800a6.600 6.600 0 0 0 11.600 2M4.500 2.900v3.500H8M15.500 17.100v-3.500H12"/>',
  stop: '<rect x="4.500" y="4.500" width="11" height="11" rx="2"/>',
  pause: '<path d="M7 4.500v11M13 4.500v11" stroke-width="2.200"/>',
  play: '<path d="M6.500 4.200v11.600L16 10z"/>',
  clear: '<path d="M5.200 5.200l9.600 9.600M14.800 5.200l-9.600 9.600"/>',
  plus: '<path d="M10 4v12M4 10h12"/>',
  minus: '<path d="M4.500 10h11"/>',
  folder: '<path d="M2.500 14.800V5.500A1.500 1.500 0 0 1 4 4h3.200c.4 0 .8.200 1.100.5l1.300 1.500H16a1.500 1.500 0 0 1 1.500 1.500v7.300a1.500 1.500 0 0 1-1.500 1.500H4a1.500 1.500 0 0 1-1.500-1.500z"/>',
  file: '<path d="M11.200 2.700H6a1.500 1.500 0 0 0-1.500 1.500v11.600A1.500 1.500 0 0 0 6 17.300h8a1.500 1.500 0 0 0 1.500-1.500V7zM11.200 2.700V7h4.300"/>',
  open: '<path d="M8.500 4.200H5a1.500 1.500 0 0 0-1.500 1.500V15A1.500 1.500 0 0 0 5 16.500h9.300a1.500 1.500 0 0 0 1.500-1.500v-3.500M12 3.500h4.500V8M16.200 3.800l-6.700 6.700"/>',
  gear: '<path d="M3 6.200h6.800M14.200 6.200H17M3 13.800h2.800M10.200 13.800H17"/><circle cx="12" cy="6.200" r="2.200"/><circle cx="8" cy="13.800" r="2.200"/>',
  drive: '<rect x="2.500" y="6" width="15" height="8" rx="1.800"/><path d="M5.800 10h4M14 10v.1"/>',
  right: '<path d="M3.500 10h13M11.500 5l5 5-5 5"/>',
  left: '<path d="M16.500 10h-13M8.500 5l-5 5 5 5"/>',
  both: '<path d="M3.500 7h12.700M12.800 3.500 16.300 7l-3.500 3.500M16.500 13H3.800M7.200 9.500 3.700 13l3.500 3.500"/>',
  equal: '<path d="M5 7.800h10M5 12.200h10"/>',
  check: '<path d="M4.200 10.600l3.900 3.900 7.700-8.700"/>',
  warning: '<path d="M10 3.200l7.300 12.900H2.700zM10 8.300v3.500M10 13.700v.1"/>',
  error: '<circle cx="10" cy="10" r="7.200"/><path d="M10 6.300v4.300M10 13.500v.1"/>',
  question: '<circle cx="10" cy="10" r="7.200"/><path d="M7.900 8a2.150 2.150 0 1 1 3.200 1.900c-.7.400-1.100.8-1.100 1.500M10 13.900v.1"/>',
  info: '<circle cx="10" cy="10" r="7.200"/><path d="M10 9.300v4.400M10 6.300v.1"/>',
  clock: '<circle cx="10" cy="10" r="7.200"/><path d="M10 5.900V10l2.800 1.700"/>',
  filter: '<path d="M3 4.300h14l-5.400 6.300v4.600l-3.200 1.600v-6.200z"/>',
  trash: '<path d="M3.500 5.600h13M7.800 5.600V3.500h4.400v2.100M5 5.600l.7 10a1.500 1.500 0 0 0 1.500 1.400h5.600a1.500 1.500 0 0 0 1.500-1.400l.7-10M8.400 8.800v4.900M11.600 8.800v4.900"/>',
  edit: '<path d="M3.500 16.500l.8-3.600 9.100-9.100a1.600 1.600 0 0 1 2.300 0l.5.500a1.600 1.600 0 0 1 0 2.300l-9.100 9.100zM11.800 5.400l2.800 2.800"/>',
  key: '<circle cx="6.800" cy="13.200" r="3.500"/><path d="M9.300 10.700l7.200-7.200M13.300 6.700l2.500 2.500M11.300 8.700l1.500 1.500"/>',
  undo: '<path d="M4 7.800h8.200a4 4 0 0 1 0 8H8M7.500 4.300L4 7.800l3.500 3.500"/>',
  up: '<path d="M10 16V4M5 9l5-5 5 5"/>',
  down: '<path d="M10 4v12M5 11l5 5 5-5"/>',
  chevron: '<path d="M5.500 8l4.500 4.500L14.500 8"/>',
  screen: '<rect x="2.500" y="3.500" width="15" height="10" rx="1.800"/><path d="M7 16.800h6M10 13.500v3.300"/>',
  list: '<path d="M7.200 5.500H17M7.200 10H17M7.200 14.500H17M3.500 5.500v.1M3.500 10v.1M3.500 14.500v.1"/>',
  transfer: '<path d="M6.500 16.300V3.700M3 7.200l3.500-3.500L10 7.200M13.500 3.700v12.600M10 12.800l3.500 3.500 3.500-3.500"/>',
  command: '<rect x="2.500" y="3.500" width="15" height="13" rx="2"/><path d="M6 7.800l2.500 2.300L6 12.400M10.500 12.600H14"/>',
  layers: '<path d="M10 3.200l7 3.500-7 3.500-7-3.500zM3 10.200l7 3.500 7-3.500M3 13.500l7 3.500 7-3.500"/>',
  versions: '<path d="M3.800 6.800A7 7 0 1 1 3 10M3.500 3.300v3.700h3.700M10 6.300v4l2.800 1.600"/>',
};

export function icon(name, cls = '') {
  const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  s.setAttribute('viewBox', '0 0 20 20');
  s.setAttribute('class', `icon ${cls}`);
  s.setAttribute('aria-hidden', 'true');
  s.innerHTML = ICONS[name] || '';
  return s;
}

export function button(label, onclick, { icon: i, cls = '', title, disabled, key } = {}) {
  return h('button', {
    type: 'button',
    class: `btn ${cls}${label ? '' : ' icon-only'}`,
    title: title ? title + (key ? ` (${keys(key)})` : '') : undefined,
    'aria-label': label ? undefined : title,
    disabled,
    onclick,
  }, i && icon(i), label && h('span', { class: 'ellipsis' }, label));
}

// ---------------------------------------------------------------- formatting

export function bytes(n) {
  if (n < 1024) return ltr(`${n} B`);
  let u = -1;
  do { n /= 1024; u++; } while (n >= 1023.95 && u < 4);
  return ltr(`${num(n, n < 10 ? 2 : n < 100 ? 1 : 0)} ${['KB', 'MB', 'GB', 'TB', 'PB'][u]}`);
}

const two = (n) => String(n).padStart(2, '0');
export function dateTime(ms) {
  const d = new Date(ms);
  return ltr(`${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}`);
}

export function duration(s) {
  if (s < 60) return t('time.short.seconds', { s: Math.round(s) });
  if (s < 3600) return t('time.short.minutes', { min: Math.floor(s / 60), s: Math.round(s % 60) });
  return t('time.short.hours', { h: Math.floor(s / 3600), min: Math.floor((s % 3600) / 60) });
}

export function ago(sec) {
  const d = Date.now() / 1000 - sec;
  if (d < 60) return t('time.now');
  if (d < 3600) return t('time.minutes_ago', { n: Math.floor(d / 60) });
  if (d < 86400) return t('time.hours_ago', { n: Math.floor(d / 3600) });
  return dateTime(sec * 1000);
}

export const minutes = (m) => (m % 1440 === 0 && m ? t('time.days', { n: m / 1440 }) : m % 60 === 0 && m ? t('time.hours', { n: m / 60 }) : t('time.minutes', { n: m }));

// ---------------------------------------------------------------- toasts

export function toast(text, kind = 'info') {
  const close = () => el.remove();
  const el = h('div', { class: `toast ${kind}` }, icon(kind === 'error' ? 'error' : 'info'), h('span', {}, text),
    button('', close, { icon: 'clear', cls: 'flat', title: t('button.dismiss') }));
  // An open dialog hides everything outside it.
  const dialogs = document.querySelectorAll('dialog[open]');
  const host = $('toasts');
  (dialogs.length ? dialogs[dialogs.length - 1] : document.body).append(host);
  host.append(el);
  setTimeout(close, kind === 'error' ? 12000 : 4500);
}

// ---------------------------------------------------------------- menus

let openMenu = null;

export function closeMenu() {
  if (!openMenu) return;
  const m = openMenu;
  openMenu = null;
  m.el.remove();
  m.onclose?.();
  if (m.focus?.isConnected) m.focus.focus();
}

/**
 * Show a pop-up menu. `at` is an element or {x, y}.
 * Items: '-' or {label, icon, key, checked, disabled, danger, action, heading}.
 */
export function menu(at, items, onclose) {
  closeMenu();
  const el = h('div', { class: 'menu', role: 'menu', tabindex: '-1' });
  for (const i of items.filter(Boolean)) {
    if (i === '-') {
      el.append(h('div', { class: 'menu-line', role: 'separator' }));
    } else if (i.heading) {
      el.append(h('div', { class: 'menu-heading' }, i.heading));
    } else {
      el.append(h('button', {
        type: 'button',
        class: `menu-item${i.danger ? ' danger' : ''}`,
        role: i.checked === undefined ? 'menuitem' : 'menuitemcheckbox',
        'aria-checked': i.checked === undefined ? undefined : String(!!i.checked),
        disabled: i.disabled,
        title: i.title,
        onclick: () => { closeMenu(); i.action(); },
      },
      h('span', { class: 'menu-mark' }, i.checked ? icon('check') : i.icon ? icon(i.icon) : null),
      h('span', { class: 'menu-label' }, i.label), h('span', { class: 'menu-key' }, keys(i.key))));
    }
  }
  const host = document.querySelector('dialog[open]') || document.body;
  host.append(el);
  const r = at instanceof Element ? at.getBoundingClientRect() : { left: at.x, right: at.x, bottom: at.y, top: at.y };
  // A menu of the menu bar that is higher than the window scrolls below its name.
  if (el.scrollHeight > el.clientHeight && r.bottom < innerHeight / 4) el.style.maxHeight = `${innerHeight - r.bottom - 5}px`;
  const fits = r.bottom + el.offsetHeight + 4 <= innerHeight;
  const left = isRightToLeft() ? r.right - el.offsetWidth : r.left;
  el.style.left = `${Math.max(4, Math.min(left, innerWidth - el.offsetWidth - 4))}px`;
  el.style.top = `${fits ? r.bottom + 1 : Math.max(4, r.top - el.offsetHeight - 1)}px`;
  el.addEventListener('keydown', (e) => {
    const all = [...el.querySelectorAll('button:not(:disabled)')];
    const n = all.indexOf(document.activeElement);
    const go = { ArrowDown: n + 1, ArrowUp: n < 0 ? all.length - 1 : n - 1, Home: 0, End: all.length - 1 }[e.key];
    if (go !== undefined) all[(go + all.length) % all.length]?.focus();
    else if (e.key === 'Escape') closeMenu();
    else return;
    e.preventDefault();
    e.stopPropagation();
  });
  openMenu = { el, onclose, focus: document.activeElement };
  el.focus();
  if (el.scrollHeight > el.clientHeight) el.querySelector('[aria-checked=true]')?.scrollIntoView({ block: 'center' });
}

addEventListener('pointerdown', (e) => {
  if (openMenu && !openMenu.el.contains(e.target)) {
    openMenu.focus = null;
    closeMenu();
  }
}, true);
addEventListener('blur', closeMenu);
addEventListener('resize', closeMenu);

// ---------------------------------------------------------------- dialogs

/**
 * Lets people move a dialog by its title. `spot` remembers where to: { left, top }, or nothing as
 * long as it is in the middle. Without a transform, because that would take along the messages and
 * menus inside of it.
 */
function movable(d, spot) {
  const head = d.querySelector('header');
  const put = () => {
    if (spot.left === undefined) return;
    // Enough of the title stays in sight to bring the dialog back.
    spot.left = Math.min(Math.max(spot.left, 120 - d.offsetWidth), innerWidth - 120);
    spot.top = Math.min(Math.max(spot.top, 0), innerHeight - head.offsetHeight);
    Object.assign(d.style, { margin: '0', inset: `${spot.top}px auto auto ${spot.left}px` });
  };
  head.addEventListener('pointerdown', (e) => {
    if (e.button || e.target.closest('button')) return;
    const { left, top } = d.getBoundingClientRect();
    const move = (m) => {
      Object.assign(spot, { left: left + m.clientX - e.clientX, top: top + m.clientY - e.clientY });
      put();
    };
    head.setPointerCapture(e.pointerId);
    head.addEventListener('pointermove', move);
    head.addEventListener('lostpointercapture', () => head.removeEventListener('pointermove', move), { once: true });
  });
  addEventListener('resize', put);
  d.addEventListener('close', () => removeEventListener('resize', put));
  put();
}

/**
 * Show a modal dialog. `buttons` is [label, result, class][]; `before(result)` may return
 * false to keep it open. `status` is shown beside the buttons. With a `spot`, people can move it,
 * see `movable`. Resolves with the result, or null when dismissed.
 */
export function dialog(title, body, buttons, { cls = '', before, status, spot } = {}) {
  return new Promise((resolve) => {
    let result = null;
    const finish = async (r) => {
      if (before && (await before(r)) === false) return;
      result = r;
      d.close();
    };
    const d = h('dialog', { class: `dialog ${cls}${spot ? ' movable' : ''}`, 'aria-label': title },
      h('form', { method: 'dialog', onsubmit: (e) => { e.preventDefault(); const b = buttons.find((x) => x[2]?.includes('primary')); if (b) finish(b[1]); } },
        h('header', {}, h('h2', {}, title), button('', () => d.close(), { icon: 'clear', cls: 'flat', title: t('button.close') })),
        h('div', { class: 'dialog-body' }, body),
        h('footer', {}, status && h('div', { class: 'grow' }, status), buttons.map(([label, r, c = '']) => h('button', {
          type: c.includes('primary') ? 'submit' : 'button',
          class: `btn ${c}`,
          onclick: c.includes('primary') ? undefined : () => finish(r),
        }, label)))));
    d.addEventListener('close', () => {
      document.body.append($('toasts'));
      d.remove();
      resolve(result);
    });
    document.body.append(d);
    d.showModal();
    if (spot) movable(d, spot);
    (d.querySelector('[autofocus]') || d.querySelector('footer .primary') || d).focus();
    d.querySelector('input[autofocus]')?.select();
  });
}

export const confirm = (title, text, action, danger) => dialog(title, h('div', { class: `asked${danger ? ' danger' : ''}` }, icon(danger ? 'warning' : 'question'), h('p', {}, text)),
  [[t('button.cancel'), false], [action, true, danger ? 'primary danger' : 'primary']], { cls: 'small' });

export async function prompt(title, label, value) {
  const input = h('input', { type: 'text', value, autofocus: true, maxlength: 200 });
  const ok = await dialog(title, h('label', { class: 'stack' }, label, input),
    [[t('button.cancel'), false], [t('button.ok'), true, 'primary']], { cls: 'small' });
  return ok && input.value.trim() ? input.value.trim() : null;
}

/** Name of a folder for headings and choices. */
export function place(location) {
  const inside = (path) => (!path || path.startsWith('/') ? path || '' : `/${path}`);
  if (location?.host) return `${location.type}://${location.host}${inside(location.path || location.folder)}`;
  if (location?.bucket) return `s3://${location.bucket}${inside(location.prefix)}`;
  return location?.path || location?.url || '';
}
/** The operating system can show it. */
export const isLocal = (location) => ['folder', 'removable'].includes(location?.type);
export function shortPlace(path) {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : path;
}
