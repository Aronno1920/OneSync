// Texts and number formats of the interface in the current language. The catalogs belong to
// the engine, which uses the same ones for its own messages. See `locales`.

let code = 'en';
let entries = {};
let available = [];
let rightToLeft = false;
let rules = new Intl.PluralRules('en');
let formats = [];

/** Fetch the texts of the language that is set. */
export async function loadLanguage() {
  const l = await window.__TAURI__.core.invoke('language');
  ({ code, entries, available, right_to_left: rightToLeft } = l);
  // The artificial language for tests follows English rules.
  const locale = code.startsWith('qps') ? 'en' : code;
  rules = new Intl.PluralRules(locale);
  // The engine writes European digits as well.
  formats = [0, 1, 2].map((n) => new Intl.NumberFormat(`${locale}-u-nu-latn`, { minimumFractionDigits: n, maximumFractionDigits: n }));
  document.documentElement.lang = code;
  document.documentElement.dir = rightToLeft ? 'rtl' : 'ltr';
  for (const el of document.querySelectorAll('[data-text]')) el.textContent = t(el.dataset.text);
  for (const el of document.querySelectorAll('[data-label]')) el.setAttribute('aria-label', t(el.dataset.label));
}

/** Code, own name and English name of every language: [code, name, english][]. */
export const languages = () => available;
export const languageCode = () => code;
export const isRightToLeft = () => rightToLeft;

/** Keeps the order of dates, sizes and keys, which would be mixed up in a text from right to left. */
export const ltr = (s) => (rightToLeft && s ? `\u2066${s}\u2069` : s);

export const num = (n, decimals = 0) => formats[decimals].format(n || 0);

export const has = (key) => key in entries;

/** A text by its key. `args` fills in `{name}`; the number `n` selects singular or plural. */
export function t(key, args = {}) {
  let text = entries[key];
  if (text && typeof text === 'object') text = text[rules.select(args.n)] ?? text.other;
  if (text === undefined) return key;
  return text.replace(/\{(\w+)\}/g, (all, name) => {
    const v = args[name];
    return v === undefined ? all : typeof v === 'number' ? num(v) : String(v);
  });
}

/** Several texts in a row, with the comma of the language. */
export const list = (texts) => (texts.length ? texts.reduce((a, b) => t('filter.and', { a, b })) : '');

const KEYS = { Ctrl: 'key.ctrl', Shift: 'key.shift', Space: 'key.space', Del: 'key.delete', Esc: 'key.escape' };
/** A key combination as it is printed on the keyboards of the language. */
export const keys = (k) => (k ? ltr(k.split('+').map((x) => (KEYS[x] ? t(KEYS[x]) : x)).join('+')) : '');
