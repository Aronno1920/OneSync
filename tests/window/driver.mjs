// Drives the real OneSync window through the debugging port of WebView2.
//   node driver.mjs <script.mjs>
// The script exports a function that gets the helpers below. Clicks and keys are real input
// events, so that a covered or disabled button fails the test.
import { writeFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const PORT = 9333; // must match run-all.ps1
const root = process.env.ONESYNC_TEST;
setTimeout(() => { console.log('ERROR time limit reached'); process.exit(2); }, 400000).unref();

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let target;
for (let i = 0; i < 60 && !target; i++) {
  try { target = (await (await fetch(`http://127.0.0.1:${PORT}/json`)).json()).find((p) => p.type === 'page'); } catch { /* not ready */ }
  if (!target) await sleep(500);
}
if (!target) { console.log('ERROR the window did not appear'); process.exit(2); }

const socket = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((yes, no) => { socket.onopen = yes; socket.onerror = no; });
let last = 0;
let failures = 0;
const pending = new Map();
socket.onmessage = (m) => {
  const d = JSON.parse(m.data);
  if (d.id) { pending.get(d.id)(d); pending.delete(d.id); return; }
  const p = d.params;
  // Any script error in the window is a failure, whatever the test looks at.
  if (d.method === 'Runtime.exceptionThrown') { failures++; console.log('FAIL script error:', p.exceptionDetails.exception?.description || p.exceptionDetails.text); }
  if (d.method === 'Log.entryAdded' && p.entry.level === 'error') { failures++; console.log('FAIL logged error:', p.entry.text, p.entry.url || ''); }
};
const send = (method, params = {}) => new Promise((r) => { pending.set(++last, r); socket.send(JSON.stringify({ id: last, method, params })); });
for (const part of ['Runtime', 'Log', 'Page']) await send(`${part}.enable`);

const ok = (name, passed, detail = '') => { console.log(passed ? `ok   ${name}` : `FAIL ${name}   <<${detail}>>`); if (!passed) failures++; };

/** Evaluate an expression in the window. */
const ev = async (expression) => {
  const { result: r } = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true, userGesture: true });
  if (r?.exceptionDetails) throw new Error(`${expression} -> ${r.exceptionDetails.exception?.description || r.exceptionDetails.text}`);
  return r?.result?.value;
};
const waitFor = async (expression, ms = 15000) => {
  const start = Date.now();
  while (Date.now() - start < ms) { if (await ev(expression)) return; await sleep(50); }
  throw new Error(`timeout: ${expression}`);
};
/** Give the page another size, as if the window had been changed. */
const resize = (width, height) => send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
const shot = async (name) => writeFileSync(`${root}\\shots\\${name}.png`, Buffer.from((await send('Page.captureScreenshot', { format: 'png' })).result.data, 'base64'));

const MODIFIERS = { ctrl: 2, shift: 8 };
const CODES = { Enter: 13, Escape: 27, ArrowDown: 40, ArrowUp: 38, ArrowLeft: 37, ArrowRight: 39, Delete: 46, F5: 116, ' ': 32 };
const key = async (k, ...held) => {
  const modifiers = held.reduce((sum, m) => sum | MODIFIERS[m], 0);
  const windowsVirtualKeyCode = CODES[k] || k.toUpperCase().charCodeAt(0);
  for (const type of ['keyDown', 'keyUp']) await send('Input.dispatchKeyEvent', { type, key: k, windowsVirtualKeyCode, modifiers, text: type === 'keyDown' && k === 'Enter' ? '\r' : undefined });
};
const type = (text) => send('Input.insertText', { text });

/** Click the first visible element that matches the selector and, if given, the text or title. */
const click = async (selector, text, { button = 'left', held } = {}) => {
  const at = await ev(`(() => {
    const all = [...document.querySelectorAll(${JSON.stringify(selector)})].filter((e) => e.getClientRects().length);
    const text = ${JSON.stringify(text ?? null)};
    const e = text === null ? all[0] : all.find((e) => e.textContent.trim() === text) || all.find((e) => (e.textContent + '|' + (e.title || '')).includes(text));
    if (!e) return null;
    e.scrollIntoView({ block: 'nearest' });
    const r = e.getBoundingClientRect();
    return { x: r.x + r.width / 2, y: r.y + r.height / 2, disabled: !!e.disabled };
  })()`);
  if (!at) throw new Error(`not found: ${selector} ${text ?? ''}`);
  if (at.disabled) throw new Error(`disabled: ${selector} ${text ?? ''}`);
  const event = { x: at.x, y: at.y, button, clickCount: 1, modifiers: held ? MODIFIERS[held] : 0 };
  await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: at.x, y: at.y });
  await send('Input.dispatchMouseEvent', { type: 'mousePressed', ...event });
  await send('Input.dispatchMouseEvent', { type: 'mouseReleased', ...event });
  await sleep(150);
};

/** Press the button of the mouse on an element and move it from there. */
const drag = async (selector, dx, dy) => {
  const { x, y } = await ev(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return { x: Math.max(r.x, 0) + 10, y: r.y + r.height / 2 }; })()`);
  await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
  await send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
  for (const part of [0.3, 0.7, 1]) await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: x + dx * part, y: y + dy * part, button: 'left', buttons: 1 });
  await send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: x + dx, y: y + dy, button: 'left', clickCount: 1 });
  await sleep(150);
};

// ---- helpers that know OneSync

/** Open the options at a page. */
const openOptions = async (page) => {
  await key('o', 'ctrl'); await waitFor(`document.querySelector('dialog[open] .options')`);
  if (page) await showPage(page);
};
const showPage = async (page) => { await click(`.options-nav button[data-page="${page}"]`); await sleep(200); };
const dialogClosed = async () => { await waitFor(`!document.querySelector('dialog[open]')`); await sleep(400); };
/** The control of a setting in the topmost dialog, by the name that its texts have. `kind` tells several apart; CHECKBOX is the one in front of the name. */
const CHECKBOX = ':scope > input';
const control = (setting, kind = 'input,select') => `[...document.querySelectorAll('dialog[open]')].pop().querySelector('[data-setting="${setting}"]').querySelector(${JSON.stringify(kind)})`;
/** Change a control the way a user does. For lists and radio buttons, `value` is a choice or the beginning of one. */
const set = (element, value) => ev(`(() => {
  const e = ${element}, v = ${JSON.stringify(value)};
  if (e.type === 'checkbox') { if (e.checked !== v) e.click(); return; }
  if (e.type === 'radio') {
    const r = [...e.closest('fieldset').querySelectorAll('[type=radio]')].find((x) => x.closest('label').textContent.trim().startsWith(v));
    if (!r) throw new Error('no choice ' + v);
    r.click();
    return;
  }
  if (e.tagName === 'SELECT') {
    const o = [...e.options].find((x) => x.text === v) ?? [...e.options].find((x) => x.text.startsWith(v));
    if (!o) throw new Error('no option ' + v);
    e.selectedIndex = o.index;
  }
  else { e.value = v; e.dispatchEvent(new Event('input', { bubbles: true })); }
  e.dispatchEvent(new Event('change', { bubbles: true }));
})()`);
const text = (selector) => ev(`document.querySelector(${JSON.stringify(selector)})?.innerText ?? ''`);
/** Wait until the text next to the buttons starts like this. */
const state = (start, ms) => waitFor(`document.querySelector('.state-text')?.textContent.startsWith(${JSON.stringify(start)})`, ms);
const errors = () => ev(`[...document.querySelectorAll('.toast.error')].map((t) => t.innerText).join(' / ')`);
const ready = async () => { await waitFor(`document.querySelector('#menubar button')`); await sleep(500); };
const setFolder = async (n, path) => {
  await click(`#folders input[data-root="${n}"]`);
  await ev(`document.querySelector('#folders input[data-root="${n}"]').select()`);
  await type(path); await key('Enter'); await sleep(400);
};
const createJob = async (name, ...folders) => {
  await click('.welcome button'); await waitFor(`document.querySelector('dialog[open]')`);
  await type(name); await key('Enter'); await waitFor(`document.querySelector('#folders input')`);
  for (const [n, f] of folders.entries()) await setFolder(n, f);
};

try {
  const script = (await import(pathToFileURL(process.argv[2]))).default;
  await script({ root, ev, shot, resize, key, type, click, drag, sleep, waitFor, ok, text, state, errors, ready, setFolder, createJob, openOptions, showPage, dialogClosed, control, CHECKBOX, set });
} catch (e) {
  failures++;
  console.log('ERROR', e.message || e);
  try { await shot('error'); } catch { /* the window may be gone */ }
}
socket.close();
process.exit(failures ? 1 : 0);
