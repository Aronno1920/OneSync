// Inclusion and exclusion filters: the two tabs, adding, editing, moving and removing rules,
// messages about unusable rules, checking a path, and the effect in analysis and synchronization.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';

export default async ({ root, ev, shot, key, type, click, sleep, waitFor, ok, state, text, errors, ready, createJob, openOptions, showPage, dialogClosed, control, CHECKBOX, set }) => {
  const [A, B] = [`${root}\\A`, `${root}\\B`];
  const job = () => JSON.parse(readFileSync(`${root}\\data\\settings.json`, 'utf8')).jobs[0];
  const patterns = (list) => list.map((f) => f.pattern).join();
  const tab = async (side) => { await click(`[data-tab="${side}"]`); await sleep(200); };
  const list = () => ev(`[...document.querySelectorAll('.tab-panel .rule')].map((r) => r.querySelector('code').textContent + ': ' + r.querySelector('small').textContent).join(' | ')`);
  const add = async (pattern) => { await click('.quick'); await ev(`document.querySelector('.quick').select()`); await type(pattern); await sleep(250); await key('Enter'); await sleep(300); };
  const clear = async () => { await set(`document.querySelector('.quick')`, ''); await sleep(200); };
  const top = (selector) => `[...document.querySelectorAll('dialog[open]')].pop().querySelector(${JSON.stringify(selector)})`;
  const second = () => waitFor(`document.querySelectorAll('dialog[open]').length === 2`);
  const first = () => waitFor(`document.querySelectorAll('dialog[open]').length === 1`);
  const verdict = async (path, kind = 'File') => {
    await set(`document.querySelector('[data-setting="filters.try"] input')`, path);
    await set(`document.querySelector('[data-setting="filters.try"] select')`, kind);
    await sleep(300);
    return text('.verdict');
  };

  for (const f of ['Docs\\note.tmp', 'Docs\\Archive\\deep.txt', 'Projects\\cache\\c.txt']) { mkdirSync(`${A}\\${f}`.replace(/\\[^\\]+$/, ''), { recursive: true }); writeFileSync(`${A}\\${f}`, f); }
  await ready(); await createJob('Documents', A, B);

  console.log('-- two tabs');
  await openOptions('filters');
  ok('inclusion and exclusion side by side', await ev(`(() => { const [i, e] = [...document.querySelectorAll('.tabs [role=tab]')], a = i.getBoundingClientRect(), b = e.getBoundingClientRect(); return i.textContent.startsWith('Inclusion filter') && e.textContent.startsWith('Exclusion filter') && a.top === b.top && b.left >= a.right; })()`), await text('.tabs'));
  ok('without rules everything takes part', (await text('.summary')).startsWith('All files and folders are synchronized'));
  await tab('include'); ok('each tab says what it does', (await text('.tab-panel')).includes('match at least one of these rules take part'), await text('.tab-panel'));
  await key('ArrowRight'); await sleep(200);
  ok('arrow keys switch tabs', await ev(`document.activeElement.dataset.tab === 'exclude' && document.activeElement.getAttribute('aria-selected') === 'true'`));
  ok('and the other explains itself', (await text('.tab-panel')).includes('Exclusion always wins'));

  console.log('-- add rules');
  await click('.quick'); await type('*.tmp'); await sleep(300); await shot('70-new-rule');
  ok('the effect is explained while typing', (await text('.effect')).includes('*.tmp'), await text('.effect'));
  await key('Enter'); await sleep(300);
  ok('Enter adds the rule and keeps the dialog', (await list()).startsWith('*.tmp: ') && await ev(`!!document.querySelector('dialog[open]')`), await list());
  await add('cache');
  ok('the tab counts its rules', (await text('[data-tab="exclude"] .count')) === '2' && (await text('[data-tab="include"] .count')) === '0');
  await add('cache'); ok('the same rule twice is refused', (await text('[data-tab="exclude"] .count')) === '2' && (await text('#toasts')).includes('in the list already'));

  console.log('-- unusable rules');
  for (const [pattern, why] of [['', 'empty'], ['a|b', '|'], ['C:\\Docs', '\\'], ['..\\Docs', '..']]) {
    await clear(); await add(pattern);
    const said = await text('.tab-panel .effect');
    ok(`"${pattern}" is refused with a reason: ${said.trim()}`, (await text('[data-tab="exclude"] .count')) === '2' && await ev(`document.querySelector('.tab-panel .effect').classList.contains('bad')`) && said.trim().length > 20 && (why === 'empty' || said.includes(why)), said);
  }
  await clear();

  console.log('-- examples, conditions, editing, moving, removing');
  await click('.tab-panel summary'); await click('.examples button', 'Thumbs.db'); await sleep(200);
  ok('an example fills in the new rule', (await ev(`document.querySelector('.quick').value`)) === 'Thumbs.db'); await clear();
  await click('.add-row button', 'More conditions'); await second(); await sleep(200); await shot('71-conditions');
  await set(control('filter.pattern'), '*.iso'); await set(control('filter.min_size', CHECKBOX), true); await set(control('filter.min_size', 'input[type=number]'), '5'); await sleep(200);
  ok('conditions are explained', (await ev(`${top('footer .effect')}.textContent`)).includes('5 MB'), await ev(`${top('footer .effect')}.textContent`));
  await set(control('filter.max_size', CHECKBOX), true); await set(control('filter.max_size', 'input[type=number]'), '1'); await sleep(200);
  await ev(`${top('footer .primary')}.click()`); await sleep(300);
  ok('contradicting sizes keep the window open', await ev(`document.querySelectorAll('dialog[open]').length === 2 && ${top('footer .effect')}.classList.contains('bad')`), await ev(`${top('footer .effect')}.textContent`));
  await set(control('filter.max_size', CHECKBOX), false); await sleep(200); await ev(`${top('footer .primary')}.click()`); await first(); await sleep(300);
  ok('rule with a condition', (await list()).includes('*.iso: ') && (await list()).includes('5 MB'), await list());
  await click('.rule:nth-child(3) button', 'Edit this rule'); await second(); await sleep(200); await set(control('filter.pattern'), '*.img'); await sleep(200); await ev(`${top('footer .primary')}.click()`); await first(); await sleep(300);
  ok('rule edited', (await list()).includes('*.img') && !(await list()).includes('*.iso'), await list());
  await click('.rule:nth-child(3) button', 'Move to the inclusion filter'); await sleep(300);
  ok('rule moved', (await text('[data-tab="include"] .count')) === '1' && (await text('[data-tab="exclude"] .count')) === '2');
  await tab('include'); await click('.rule button', 'Remove this rule'); await sleep(300);
  ok('rule removed', (await text('[data-tab="include"] .count')) === '0' && (await text('.tab-panel .list')).includes('everything takes part'));

  console.log('-- both together');
  await add('\\Docs'); await add('*.jpg');
  ok('summary', (await text('.summary')).includes('2 inclusion rules') && (await text('.summary')).includes('2 exclusion rules'), await text('.summary'));
  await shot('72-inclusion');
  for (const [path, kind, start, why] of [
    ['\\Docs\\readme.txt', 'File', 'Takes part', '\\Docs'], ['\\Docs\\note.tmp', 'File', 'Is left out', '*.tmp'], ['\\Projects\\plan.txt', 'File', 'Is left out', ''],
    ['\\Projects\\photo.jpg', 'File', 'Takes part', '*.jpg'], ['\\Projects\\cache\\c.jpg', 'File', 'Is left out', 'cache'], [`${A}\\Docs\\Archive`, 'Folder', 'Takes part', '\\Docs']]) {
    const said = await verdict(path, kind);
    ok(`${path}: ${said.replace(/\s+/g, ' ')}`, said.startsWith(start) && said.includes(why), said + ' / ' + why);
  }
  await ev(`document.querySelector('.verdict').scrollIntoView({ block: 'center' })`); await shot('73-check-a-path');
  await click('dialog[open] footer button', 'OK'); await dialogClosed();
  const j = job();
  ok('saved', patterns(j.include) === '\\Docs,*.jpg' && patterns(j.exclude) === '*.tmp,cache', JSON.stringify([j.include, j.exclude]));

  console.log('-- the same decision everywhere');
  await click('#actions button', 'Analyze'); await state('Analysis finished'); await sleep(300);
  await click('#tabs [data-tab="excluded"]'); await sleep(400); await shot('74-excluded');
  const rows = await ev(`[...document.querySelectorAll('.tr .name')].map((r) => r.title.replace('\\n', ': ')).join(' | ')`);
  ok('the analysis lists what is left out, with the rule', rows.includes('note.tmp') && rows.includes('*.tmp') && rows.includes('plan.txt') && rows.includes('cache'), rows);
  await click('#actions button', 'Synchronize'); await state('Finished'); await sleep(300);
  const copied = ['Docs\\readme.txt', 'Docs\\Archive\\deep.txt', 'Projects\\photo.jpg'], left = ['Docs\\note.tmp', 'Projects\\plan.txt', 'Projects\\cache'];
  ok('exactly the included files were copied', copied.every((f) => existsSync(`${B}\\${f}`)) && !left.some((f) => existsSync(`${B}\\${f}`)), [...copied, ...left].map((f) => `${f} ${existsSync(`${B}\\${f}`)}`).join(', '));
  ok('nothing was removed at the source', left.every((f) => existsSync(`${A}\\${f}`)));

  await openOptions('filters'); await showPage('rules'); await showPage('filters');
  ok('the rules are shown again', (await text('[data-tab="include"] .count')) === '2' && (await text('[data-tab="exclude"] .count')) === '2');
  await key('Escape'); await dialogClosed();
  ok('no error message', (await errors()) === '', await errors());
};
