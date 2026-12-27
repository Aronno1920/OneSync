// DOM helpers, formatting, pop-up menus, dialogs and the bridge to the engine.

import { keys, num, t } from './i18n.js';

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
  // A select accepts its value only once it has options.
  if (value !== undefined) el.value = value;
  return el;
}

export const $ = (id) => document.getElementById(id);

const ICONS = {
  analyze: '<circle cx="7" cy="7" r="4.5"/><path d="M10.5 10.5 14 14"/>',
  sync: '<path d="M2.5 6.5A5.6 5.6 0 0 1 13 5M13 2v3.2H9.8M13.500 9.500A5.600 5.600 0 0 1 3 11M3 14v-3.200h3.200"/>',
  stop: '<rect x="3.500" y="3.500" width="9" height="9" rx="1"/>',
  pause: '<path d="M5.500 3.500v9M10.500 3.500v9"/>',
  play: '<path d="M5 3.200v9.600l7.500-4.800z"/>',
  clear: '<path d="M4 4l8 8M12 4l-8 8"/>',
  plus: '<path d="M8 3v10M3 8h10"/>',
  minus: '<path d="M3.500 8h9"/>',
  folder: '<path d="M1.800 12.500v-9h4.400l1.500 1.800h6.500v7.200z"/>',
  file: '<path d="M4 1.800h5l3 3v9.400H4zM9 1.800v3h3"/>',
  open: '<path d="M7 3H3v10h10V9M9.500 2.500h4v4M13.300 2.700 7.500 8.500"/>',
  gear: '<circle cx="8" cy="8" r="2.200"/><path d="M8 1.800v2M8 12.200v2M1.800 8h2M12.200 8h2M3.600 3.600 5 5M11 11l1.400 1.400M12.400 3.600 11 5M5 11l-1.400 1.400"/>',
  drive: '<rect x="2" y="5" width="12" height="6.500" rx="1"/><path d="M11 8.300h.8"/>',
  right: '<path d="M2.500 8h11M9.500 4l4 4-4 4"/>',
  left: '<path d="M13.500 8h-11M6.500 4l-4 4 4 4"/>',
  both: '<path d="M1.500 8h13M5 4.500 1.500 8 5 11.500M11 4.500 14.500 8 11 11.500"/>',
  equal: '<path d="M4 6.200h8M4 9.800h8"/>',
  check: '<path d="M3 8.500 6.500 12 13 4.500"/>',
  warning: '<path d="M8 2 14.500 13.500h-13zM8 6.500v3.300M8 11.500v.6"/>',
  error: '<circle cx="8" cy="8" r="6"/><path d="M8 4.700v4M8 10.700v.7"/>',
  question: '<circle cx="8" cy="8" r="6"/><path d="M6.200 6.400a1.800 1.800 0 1 1 2.600 1.600c-.6.300-.8.600-.8 1.200M8 11v.6"/>',
  info: '<circle cx="8" cy="8" r="6"/><path d="M8 7.300v4M8 4.700v.6"/>',
  clock: '<circle cx="8" cy="8" r="6"/><path d="M8 4.500V8l2.500 1.500"/>',
  filter: '<path d="M2 3h12L9.500 8.500V13l-3-1.500v-3z"/>',
  trash: '<path d="M3 4.500h10M6 4.500v-2h4v2M4.500 4.500l.6 9h5.800l.6-9"/>',
  edit: '<path d="M3 13l.6-2.800 7.200-7.200 2.200 2.200-7.200 7.200z"/>',
  undo: '<path d="M3 6.500h6.500a3.300 3.300 0 0 1 0 6.600H6M5.800 3.500l-3 3 3 3"/>',
  up: '<path d="M8 13V3M4 7l4-4 4 4"/>',
  down: '<path d="M8 3v10M4 9l4 4 4-4"/>',
  chevron: '<path d="M4.500 6.500 8 10l3.500-3.500"/>',
};

export function icon(name, cls = '') {
  const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  s.setAttribute('viewBox', '0 0 16 16');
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
  if (n < 1024) return `${n} B`;
  let u = -1;
  do { n /= 1024; u++; } while (n >= 1023.95 && u < 4);
  return `${num(n, n < 10 ? 2 : n < 100 ? 1 : 0)} ${['KB', 'MB', 'GB', 'TB', 'PB'][u]}`;
}

const two = (n) => String(n).padStart(2, '0');
export function dateTime(ms) {
  const d = new Date(ms);
  return `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}`;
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
  const r = at instanceof Element ? at.getBoundingClientRect() : { left: at.x, bottom: at.y, top: at.y };
  const fits = r.bottom + el.offsetHeight + 4 <= innerHeight;
  el.style.left = `${Math.max(4, Math.min(r.left, innerWidth - el.offsetWidth - 4))}px`;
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
 * Show a modal dialog. `buttons` is [label, result, class][]; `before(result)` may return
 * false to keep it open. `status` is shown beside the buttons. Resolves with the result, or
 * null when dismissed.
 */
export function dialog(title, body, buttons, { cls = '', before, status } = {}) {
  return new Promise((resolve) => {
    let result = null;
    const finish = async (r) => {
      if (before && (await before(r)) === false) return;
      result = r;
      d.close();
    };
    const d = h('dialog', { class: `dialog ${cls}`, 'aria-label': title },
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
    (d.querySelector('[autofocus]') || d.querySelector('footer .primary') || d).focus();
    d.querySelector('input[autofocus]')?.select();
  });
}

export const confirm = (title, text, action, danger) => dialog(title, h('p', {}, text),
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
  if (location?.host) return `${location.type}://${location.host}${inside(location.path)}`;
  if (location?.bucket) return `s3://${location.bucket}${inside(location.prefix)}`;
  return location?.path || location?.url || '';
}
/** The operating system can show it. */
export const isLocal = (location) => ['folder', 'removable'].includes(location?.type);
export function shortPlace(path) {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : path;
}
