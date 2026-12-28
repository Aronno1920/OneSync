// The main workflow: create a job, analyze, change directions, synchronize, conflicts, filters,
// search and selection.
import { existsSync, readFileSync, writeFileSync, unlinkSync } from 'node:fs';

export default async ({ root, ev, shot, key, type, click, sleep, ok, state, text, errors, ready, createJob }) => {
  const [A, B] = [`${root}\\A`, `${root}\\B`];
  const rows = () => ev(`[...document.querySelectorAll('.tr')].map((r) => r.querySelector('.path').textContent + ' [' + r.querySelector('.dir').title + ']').join('; ')`);
  const hasTab = (t) => ev(`[...document.querySelectorAll('.tab')].some((e) => e.textContent === ${JSON.stringify(t)})`);
  const read = (p) => readFileSync(p, 'latin1');

  await ready(); await shot('01-empty');
  await createJob('Documents', A, B);
  ok('job created', (await text('#job-head h1')) === 'Documents');
  ok('paths kept', (await ev(`[...document.querySelectorAll('#folders input')].map((i) => i.value).join('|')`)) === `${A}|${B}`);
  await click('#actions button', 'Analyze'); await state('Analysis finished'); await sleep(300); await shot('02-analyzed');
  const log = await ev(`[...document.querySelectorAll('.log-line span')].map((l) => l.textContent)`);
  ok('the log shows every message once, the newest one first', log.length === 5 && new Set(log).size === 5 && log[0] === 'Analyzing finished, job: "Documents"' && log[4] === 'OneSync started', log.join(' | '));
  ok('its lines begin with date and time', await ev(`[...document.querySelectorAll('.log-line time')].every((e) => /^\\[\\d\\d\\/\\d\\d\\/\\d{4} \\d\\d:\\d\\d [AP]M\\]$/.test(e.textContent))`));
  ok('analysis copies nothing', !existsSync(`${B}\\Projects`));
  const tabs = await ev(`[...document.querySelectorAll('#tabs .tab')].map((e) => e.dataset.tab + (e.ariaSelected === 'true' ? '*' : '')).join()`);
  ok('"All" is the last tab and shown at first', tabs === 'new,changed,deleted,unchanged,all*', tabs);

  await click('.tr:nth-child(2) .dir'); await sleep(100); await shot('03-direction-menu');
  await click('.menu-item', 'Do nothing'); await sleep(500);
  ok('direction changed by menu', (await rows()).includes('only-b.txt [Do nothing (your choice)]') && await hasTab('Overridden1'), await rows());
  await click('.tr:nth-child(2) .name'); await key('ArrowLeft'); await sleep(500);
  ok('direction changed by key', (await rows()).includes('only-b.txt [Copy right to left'), await rows());
  await click('.tr:nth-child(3) .name'); await key('ArrowLeft'); await sleep(500);
  ok('copying from a folder without the file is refused', (await rows()).includes('readme.txt [Copy left to right]') && (await text('#toasts')).includes('there is nothing to copy'), await rows());
  await click('#actions button', 'Synchronize'); await state('Finished'); await sleep(300); await shot('04-synchronized');
  ok('A to B', existsSync(`${B}\\Projects\\photo.jpg`) && read(`${B}\\Docs\\readme.txt`).startsWith('one'));
  ok('B to A', existsSync(`${A}\\Docs\\only-b.txt`));
  ok('nothing "to copy" once finished', !(await text('#folders')).includes('to copy here'));
  const sides = await ev(`[...document.querySelectorAll('.tr')].map((r) => [r.querySelector('.path').textContent, ...[...r.querySelectorAll('.side')].map((s) => s.innerText.trim().replace(/\\s+/g, ' '))])`);
  ok('size and time of the copies are in the list', sides.length >= 5 && sides.every(([name, a, b]) => a === b && (/\.\w+$/.test(name) ? /\d.*\d\d?:\d\d/ : /^Folder$/).test(a)), JSON.stringify(sides));

  // A conflict, a change and a deletion at the same time.
  writeFileSync(`${A}\\Docs\\readme.txt`, 'changed in A'); await sleep(50); writeFileSync(`${B}\\Docs\\readme.txt`, 'changed in B too');
  unlinkSync(`${B}\\Docs\\only-b.txt`); writeFileSync(`${A}\\Projects\\plan.txt`, 'new plan');
  await click('#actions button', 'Analyze'); await state('Analysis finished'); await sleep(400); await shot('05-conflict');
  ok('conflict tab', await hasTab('Conflicts1'));
  await click('.message button', 'Show items'); await sleep(400);
  ok('only the conflict is listed', (await ev(`document.querySelectorAll('.tr').length`)) === 1);
  await click('.tr .dir'); await click('.menu-item', 'Copy left to right'); await sleep(400);
  for (let i = 0; i < 5 && await ev(`!!document.querySelector('.message.open')`); i++) { await click('.message.open button.primary'); await sleep(400); }
  await click('#actions button', 'Synchronize'); await state('Finished'); await sleep(300);
  ok('conflict solved as chosen', read(`${B}\\Docs\\readme.txt`) === 'changed in A');
  ok('deletion passed on', !existsSync(`${A}\\Docs\\only-b.txt`));
  ok('change passed on', read(`${B}\\Projects\\plan.txt`) === 'new plan');
  ok('old versions kept', existsSync(`${B}\\_ONESYNC\\Versioning`) && existsSync(`${A}\\_ONESYNC\\Versioning`));

  await click('.tab', 'All'); await click('#actions button', 'Analyze'); await state('Analysis finished'); await sleep(300);
  await ev(`[...document.querySelectorAll('.tr')].find((r) => r.textContent.includes('photo.jpg')).querySelector('.name').id = 'photo'`);
  await click('#photo', undefined, { button: 'right' }); await sleep(200); await shot('06-context-menu');
  await click('.menu-item', 'Never synchronize *.jpg'); await sleep(600);
  ok('filter added from the list', (await text('#job-head')).includes('1 filter'));
  await click('#actions button', 'Analyze'); await state('Analysis finished'); await sleep(300);
  ok('excluded tab', await hasTab('Excluded1'));

  await key('f', 'ctrl'); await type('plan'); await sleep(600);
  ok('find', (await ev(`document.querySelectorAll('.tr').length`)) === 1);
  await key('Escape'); await sleep(400);
  ok('find cleared', (await ev(`document.querySelectorAll('.tr').length`)) > 3);
  await click('.tr:nth-child(1) .name'); await click('.tr:nth-child(3) .name', undefined, { held: 'shift' }); await sleep(300);
  ok('select a range', (await text('.selection')).startsWith('3 selected'), await text('.selection'));
  await click('.tr:nth-child(2) .name', undefined, { held: 'ctrl' }); await sleep(200);
  ok('take one out', (await text('.selection')).startsWith('2 selected'), await text('.selection'));

  await click('#menubar button', 'Help'); await sleep(200);
  const help = await ev(`[...document.querySelector('.menu').children].map((e) => e.querySelector('.menu-label')?.textContent || '-').join()`);
  ok('lines separate the entries of the Help menu', help === 'User guide,-,Pro activation…,-,About OneSync', help);
  await click('.menu-item', 'About OneSync'); await sleep(300); await shot('07-about');
  const about = await text('dialog[open]');
  ok('version and developer', /OneSync \d+\.\d+\.\d+/.test(about) && about.includes('Developed by bdSpark'), about);
  await key('Escape'); await sleep(300);
  ok('no error message', (await errors()) === '', await errors());
};
