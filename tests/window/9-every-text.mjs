// Walks through every window, menu and page in one language (ONESYNC_LANGUAGE) and checks that
//  - no text is cut off, sticks out or covers another one, in the usual and the smallest window
//  - with the artificial language "qps-ploc", no text comes from anywhere but the catalogs:
//    it encloses each of them in ⟦ ⟧ and makes them longer
// languages.ps1 prepares the jobs.
import { readdirSync, readFileSync, unlinkSync, writeFileSync, utimesSync } from 'node:fs';
import { execFileSync } from 'node:child_process';

const inspect = (data, marked, languages) => {
  const wrong = new Set();
  const top = [...document.querySelectorAll('dialog[open]')].pop();
  const scope = document.querySelector('.menu') || top || document.body;
  const say = (what, e, text) => wrong.add(`${what}: "${text.trim().slice(0, 70)}" in ${e.tagName.toLowerCase()}.${String(e.className).split(' ').join('.')}`);

  // ---- texts that are not in the catalogs
  const foreign = (s) => {
    if (languages.includes(s)) return null;
    let before;
    do { before = s; s = s.replace(/⟦[^⟦⟧]*⟧/g, ' '); } while (s !== before);
    for (const d of data) s = s.replaceAll(d, ' ');
    // Variables, units, keys and the program itself have the same name everywhere.
    return s.replace(/%\w+%|<[\w ]+>|\b(OneSync|[KMGT]B|[AP]M|F\d+)\b/g, ' ').match(/\p{L}{2,}/gu);
  };
  const fixed = (e) => e.closest('code, .link, [data-setting="general.language"] option');
  // Addresses, names of computers and folders, and fingerprints that show what an entry looks like.
  const example = (text) => /^(https:\/\/\S+|SHA256:.*|[a-z\d]+([-.\/][a-z\d]+)*)$/.test(text);
  if (marked) {
    const walk = document.createTreeWalker(scope, NodeFilter.SHOW_TEXT);
    while (walk.nextNode()) {
      const e = walk.currentNode.parentElement;
      if (!fixed(e) && e.closest('body') && foreign(walk.currentNode.data)) say('not translated', e, walk.currentNode.data);
    }
    for (const e of scope.querySelectorAll('[title],[aria-label],[placeholder]')) {
      for (const a of ['title', 'aria-label', 'placeholder']) if (!fixed(e) && !(a === 'placeholder' && example(e.placeholder)) && foreign(e.getAttribute(a) || '')) say(`${a} not translated`, e, e.getAttribute(a));
    }
  }

  // ---- layout
  const style = new Map();
  const css = (e) => { if (!style.has(e)) style.set(e, getComputedStyle(e)); return style.get(e); };
  /** The part of an element that is not cut off by the elements around it. */
  const seen = (e, r) => {
    let { left, top, right, bottom } = r;
    for (let p = e.parentElement; p && p !== document.documentElement; p = p.parentElement) {
      const o = css(p);
      if (o.overflowX === 'visible' && o.overflowY === 'visible') continue;
      const b = p.getBoundingClientRect();
      left = Math.max(left, b.left); right = Math.min(right, b.right); top = Math.max(top, b.top); bottom = Math.min(bottom, b.bottom);
    }
    return { left, top, right, bottom, width: right - left, height: bottom - top };
  };
  const frame = scope.getBoundingClientRect();
  const boxes = [];
  const canvas = document.createElement('canvas').getContext('2d');
  for (const e of scope.querySelectorAll('*')) {
    if (!e.checkVisibility() || e.closest('svg, #toasts')) continue;
    const own = [...e.childNodes].filter((n) => n.nodeType === 3 && n.data.trim());
    if (e.matches('select') && e.selectedOptions[0]) {
      canvas.font = css(e).font;
      const text = e.selectedOptions[0].text;
      if (canvas.measureText(text).width > e.clientWidth - 30 && !e.title) say('choice cut off', e, text);
    }
    if (e.matches('input[placeholder]') && !e.value) {
      canvas.font = css(e).font;
      if (canvas.measureText(e.placeholder).width > e.clientWidth - 14 && !e.title) say('placeholder cut off', e, e.placeholder);
    }
    if (!own.length || e.matches('option')) continue;
    const range = document.createRange();
    range.setStartBefore(own[0]); range.setEndAfter(own[own.length - 1]);
    const r = range.getBoundingClientRect();
    if (!r.width) continue;
    const text = own.map((n) => n.data).join('');
    const v = seen(e, r);
    if (r.left < frame.left - 1 || (r.right > frame.right + 1 && v.right > frame.right + 1)) say('sticks out of the window', e, text);
    // Shortened with "…" is fine if pointing at it shows the whole text.
    const short = e.closest('.ellipsis, .menu-label, .path, .note, .size, .time');
    if (short) {
      if (short.scrollWidth > short.clientWidth + 1 && !e.closest('[title]') && !data.some((d) => text.includes(d))) say('shortened without a tooltip', e, text);
    } else if (v.width > 0 && v.width < r.width - 2 && !scrolls(e)) say('cut off', e, text);
    const box = e.closest('.btn, .tab, .chip, .direction, td, th, .setting-control');
    if (box && !short) {
      const b = box.getBoundingClientRect();
      if (r.right > b.right + 1 || r.left < b.left - 1) say('wider than its box', e, text);
    }
    if (v.width > 1 && v.height > 6) boxes.push([e, short ? seen(e, short.getBoundingClientRect()) : v, text]);
  }
  /** Whether the user can scroll sideways to the rest, with a visible scrollbar. */
  function scrolls(e) {
    for (let p = e.parentElement; p; p = p.parentElement) if (['auto', 'scroll'].includes(css(p).overflowX) && css(p).scrollbarWidth !== 'none' && p.scrollWidth > p.clientWidth) return true;
    return false;
  }
  for (const [n, [a, r, text]] of boxes.entries()) {
    for (const [b, q, other] of boxes.slice(n + 1)) {
      if (a.contains(b) || b.contains(a)) continue;
      const w = Math.min(r.right, q.right) - Math.max(r.left, q.left), h = Math.min(r.bottom, q.bottom) - Math.max(r.top, q.top);
      if (w > 2 && h > 5) say(`covers "${other.trim().slice(0, 30)}"`, a, text);
    }
  }
  return [...wrong];
};

// Every language has its own name in the options, whatever the current one is.
const LOCALES = new URL('../../locales/', import.meta.url);
const names = readdirSync(LOCALES).map((f) => JSON.parse(readFileSync(new URL(f, LOCALES), 'utf8'))['language.name']);

export default async ({ root, ev, shot, resize, key, type, click, sleep, waitFor, ok, ready, openOptions, showPage, dialogClosed }) => {
  const code = process.env.ONESYNC_LANGUAGE;
  const marked = code.startsWith('qps');
  await ready();
  // Names of jobs, files and drives stay as they are.
  const drives = (await ev(`window.__TAURI__.core.invoke('drives')`)).map((d) => d.label).filter(Boolean);
  const data = [root, 'Documents', 'Pictures', 'Nightly', 'Projects', 'Docs', 'Backup', '1234-ABCD', 'readme', 'photo', 'plan', 'only-b', 'txt', 'jpg', 'tmp', 'bak', 'nowhere', 'onesync-log.db', 'data', ...drives];
  let checked = 0;
  const failed = [];
  const look = async (name, picture) => {
    await sleep(250);
    const wrong = await ev(`(${inspect})(${JSON.stringify(data)}, ${marked}, ${JSON.stringify(names)})`);
    checked++;
    if (wrong.length) { failed.push(name); console.log(`FAIL ${code}, ${name}\n     ${wrong.slice(0, 12).join('\n     ')}`); }
    if (picture || wrong.length) await shot(`9-${code}-${name.replace(/\W+/g, '-')}`);
  };
  const escape = async () => { await key('Escape'); await dialogClosed(); };
  const open = () => waitFor(`document.querySelector('dialog[open]')`);
  const primary = () => click('#actions .btn.primary, #actions .btn:nth-child(2)');
  const analyze = () => click('#actions .btn');

  ok(`${code} is in use`, await ev(`document.documentElement.lang`) === code);
  for (const [size, width, height] of [['', 1180, 780], [' small', 860, 560]]) {
    await resize(width, height); await sleep(300);
    await look(`window${size}`);
    for (const m of ['file', 'edit', 'view', 'job', 'tools', 'help']) {
      await click(`#menubar [data-menu="menu.${m}"]`); await look(`menu ${m}${size}`, m === 'job' && !size); await key('Escape');
    }
    await click('.direction'); await look(`directions${size}`); await key('Escape');

    await openOptions();
    for (const p of await ev(`[...document.querySelectorAll('.options-nav button')].map((b) => b.dataset.page)`)) {
      await showPage(p); await look(`page ${p}${size}`, !size);
      await ev(`(() => { const e = document.querySelector('.options-page'); e.scrollTop = e.scrollHeight; })()`); await look(`page ${p}, end${size}`);
    }
    await showPage('automatic'); await ev(`document.querySelectorAll('.options-page .setting > [type=checkbox]').forEach((x) => { if (!x.checked) x.click(); })`);
    for (const n of [1, 2]) {
      await ev(`(() => { const e = document.querySelector('[data-setting="automatic.time"] select'); e.selectedIndex = ${n}; e.dispatchEvent(new Event('change')); e.scrollIntoView({ block: 'center' }); })()`); await look(`times ${n}${size}`);
    }
    await showPage('versions');
    for (const n of [1, 2, 3]) {
      await ev(`document.querySelectorAll('[data-setting="versions.keep"] select').forEach((e) => { e.selectedIndex = ${n}; e.dispatchEvent(new Event('change')); })`); await look(`old versions ${n}${size}`);
    }
    await showPage('job_actions'); await ev(`(() => { const e = document.querySelector('.options-page .setting > [type=checkbox]'); if (e.checked) e.click(); })()`); await look(`own actions${size}`);

    await showPage('filters');
    await ev(`document.querySelector('.tab-panel details').open = true`); await look(`filter examples${size}`, !size);
    for (const side of ['include', 'exclude']) {
      await click(`[data-tab="${side}"]`); await look(`${side} rules${size}`);
      await click('.quick'); await type('a|b'); await look(`unusable ${side} rule${size}`);
    }
    await ev(`(() => { const e = document.querySelector('[data-setting="filters.try"] input'); e.value = '\\\\Projects\\\\photo.jpg'; e.dispatchEvent(new Event('input')); e.scrollIntoView({ block: 'center' }); })()`); await look(`check a path${size}`);
    await ev(`document.querySelectorAll('.tab-panel .list-row .btn')[0].click()`); await waitFor(`document.querySelectorAll('dialog[open]').length === 2`);
    await look(`conditions${size}`, !size);
    await ev(`(() => { const e = [...document.querySelectorAll('dialog[open] .dialog-body')].pop(); e.scrollTop = e.scrollHeight; })()`); await look(`conditions, end${size}`);
    await key('Escape'); await waitFor(`document.querySelectorAll('dialog[open]').length === 1`);
    await escape();

    for (const n of [0, 1]) {
      await ev(`document.querySelectorAll('#folders .card')[${n}].querySelectorAll('.card-path .btn')[1].click()`); await open();
      await ev(`document.querySelector('dialog[open] details')?.setAttribute('open', '')`);
      await click('dialog[open] .button-row .btn'); await sleep(600); await look(`folder settings ${n}${size}`, !size); await escape();
    }
    for (const kind of ['sftp', 'webdav', 's3', 'onesync']) {
      await ev(`(() => { const e = document.querySelectorAll('#folders .card')[1].querySelector('select'); e.value = '${kind}'; e.dispatchEvent(new Event('change', { bubbles: true })); })()`); await open();
      await look(`folder settings ${kind}${size}`, !size); await escape();
    }
    for (const [combination, name] of [['n', 'new job'], ['r', 'rename job'], ['d', 'delete job']]) { await key(combination, 'ctrl'); await open(); await look(`${name}${size}`); await escape(); }
    for (const [m, n, name] of [['tools', 2, 'history'], ['tools', 3, 'statistics'], ['help', 1, 'activation'], ['help', 2, 'about']]) {
      await click(`#menubar [data-menu="menu.${m}"]`); await ev(`document.querySelectorAll('.menu .menu-item')[${n}].click()`); await open(); await look(`${name}${size}`); await escape();
    }

    await click('#menubar [data-menu="menu.help"]'); await ev(`document.querySelectorAll('.menu .menu-item')[1].click()`); await open();
    for (const [wrong, name] of [['1234', 'incomplete key'], [`04${'1'.repeat(102)}`, 'wrong key']]) {
      await ev(`document.querySelector('.activation-key input').select()`); await type(wrong); await key('Enter');
      await waitFor(`!document.querySelector('.problem').hidden`); await look(`${name}${size}`, !size);
    }
    await escape();

    // Analysis with a question, results, synchronization, and a job that fails.
    let clock = Date.now() / 1000 - 5000 - width;
    for (const [r, content] of [['A', 'here'], ['B', 'and there']]) { const f = `${root}\\${r}\\Docs\\readme.txt`; writeFileSync(f, content + size); utimesSync(f, clock, clock); clock += 30; }
    writeFileSync(`${root}\\A\\Projects\\plan.txt`, `newer ${width}`);
    try { unlinkSync(`${root}\\B\\Docs\\only-b.txt`); } catch { /* the second time */ }
    await analyze(); await waitFor(`document.querySelectorAll('.message.open').length > 0 && document.querySelector('#footer').hidden`); await sleep(400);
    await look(`question${size}`, true);
    for (const id of await ev(`[...document.querySelectorAll('#tabs .tab')].map((x) => x.dataset.tab)`)) { await click(`#tabs [data-tab="${id}"]`); await look(`list ${id}${size}`); }
    await click('#tabs [data-tab="all"]'); await sleep(300);
    await click('.tr:nth-child(3) .name'); await look(`one selected${size}`);
    await click('.tr:nth-child(3) .name', undefined, { button: 'right' }); await look(`context menu${size}`, !size); await key('Escape');
    await click('.tr .dir'); await look(`direction of an item${size}`); await key('Escape');
    await click('#tabs input'); await type('zzz'); await sleep(400); await look(`nothing found${size}`); await key('Escape'); await sleep(300);
    for (let i = 0; i < 5 && await ev(`!!document.querySelector('.message.open')`); i++) { await click('.message.open button.primary'); await sleep(300); }
    await primary(); await waitFor(`document.querySelector('#footer').hidden && document.querySelector('.state-text').matches('.finished')`); await look(`finished${size}`, !size);
    await ev(`document.querySelectorAll('.job')[1].click()`); await sleep(400); await look(`second job${size}`);
    await ev(`document.querySelectorAll('#folders .card')[1].querySelector('.card-path .btn').click()`); await open(); await look(`removable drive${size}`, !size); await escape();
    await analyze(); await waitFor(`document.querySelector('.message.open')`); await look(`problem${size}`, !size);
    await ev(`[...document.querySelectorAll('.message.open button')].pop().click()`); await waitFor(`!document.querySelector('.message.open')`); await sleep(500); await look(`stopped by a problem${size}`);
    await ev(`document.querySelectorAll('.job')[0].click()`); await sleep(400);
  }
  for (let n = 0; n < 2; n++) { await key('d', 'ctrl'); await open(); await click('dialog[open] footer .primary'); await dialogClosed(); }
  await look('no jobs, small', true); await resize(1180, 780); await look('no jobs');
  // The free edition on its last day, and afterwards.
  for (const [days, name] of [[9, 'last day'], [10, 'time over']]) {
    execFileSync(`${root}\\..\\bin\\onesync-keys.exe`, ['--free-edition', String(days), `${root}\\data`]);
    for (const [size, width, height] of [['', 1180, 780], [', small', 860, 560]]) {
      await resize(width, height); await key('F5'); await waitFor(`document.querySelector('#edition').matches('.over') === ${days === 10}`); await look(`${name}${size}`);
      await click('#edition'); await open(); await look(`activation, ${name}${size}`, !size); await escape();
    }
  }
  ok(`${code}: ${checked} views checked`, !failed.length, failed.join(', '));
};
