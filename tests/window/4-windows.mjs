// Paths that were just typed, and everything OneSync adds to Windows on request: start at
// logon, the Explorer menu and Task Scheduler. All entries are removed again.
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';

const run = (exe, ...args) => { try { return execFileSync(exe, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }); } catch { return ''; } };
const MENU = 'HKCU\\Software\\Classes\\Directory\\shell\\OneSync';
const logon = () => run('reg', 'query', 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run', '/v', 'OneSync');
const menu = () => run('reg', 'query', `${MENU}\\command`, '/ve');
const catalog = (code) => JSON.parse(readFileSync(new URL(`../../locales/${code}.json`, import.meta.url), 'utf8'));

export default async ({ root, ev, shot, key, type, click, sleep, waitFor, ok, state, text, errors, ready, createJob, openOptions, dialogClosed, control, set }) => {
  const [A, B, C] = ['A', 'B', 'C'].map((d) => `${root}\\${d}`);
  const job = () => JSON.parse(readFileSync(`${root}\\data\\settings.json`, 'utf8')).jobs[0];
  const box = `document.querySelector('#folders input[data-root="1"]')`;
  const hasButton = (t) => waitFor(`[...document.querySelectorAll('dialog[open] button')].some((b) => b.textContent === ${JSON.stringify(t)})`);

  await ready(); await createJob('Documents', A, B);

  console.log('-- typed paths');
  await click('#folders input[data-root="1"]'); await ev(`${box}.select()`); await type(C);
  await click('#actions button', 'Synchronize'); await state('Finished');
  ok('a path counts at once, without Enter', job().roots[1].location.path === C && existsSync(`${C}\\Projects\\photo.jpg`) && !existsSync(`${B}\\Projects`));
  await click('#folders input[data-root="1"]'); await ev(`${box}.select()`); await type(`${root}\\nowhere`); await key('Escape'); await sleep(300);
  ok('Escape brings back the saved path', (await ev(`${box}.value`)) === C && job().roots[1].location.path === C);

  if (logon() || menu()) {
    console.log('skip entries of an installed OneSync exist and are left alone');
  } else {
    console.log('-- entries in Windows');
    const both = async (on) => {
      await openOptions('general');
      for (const s of ['general.start_at_logon', 'general.explorer_menu']) await set(control(s), on);
      await click('dialog[open] footer button', 'OK'); await dialogClosed();
    };
    await both(true);
    ok('start at logon', logon().includes('OneSync.exe" -m'), logon()); ok('Explorer menu', menu().includes('--folder "%1"'), menu());
    // Without a restart, and back again for the rest of this test.
    for (const code of ['de', 'en']) {
      const c = catalog(code);
      await openOptions('general'); await set(control('general.language'), c['language.name']);
      await click('dialog[open] footer .primary'); await dialogClosed(); await sleep(300);
      ok(`Explorer menu in ${c['language.name']}`, run('reg', 'query', MENU, '/ve').includes(c['explorer.menu']), run('reg', 'query', MENU, '/ve'));
    }
    await both(false);
    ok('both removed again', !logon() && !run('reg', 'query', MENU));
  }

  console.log('-- Task Scheduler');
  const task = `OneSync_${job().id}`;
  const query = () => run('schtasks', '/Query', '/TN', task, '/V', '/FO', 'LIST');
  await openOptions('automatic');
  await hasButton('Create task'); await click('dialog[open] button', 'Create task'); await hasButton('Remove task'); await shot('50-task');
  try {
    writeFileSync(`${A}\\from the task.txt`, 'x'); run('schtasks', '/Run', '/TN', task);
    for (let i = 0; i < 150 && !existsSync(`${C}\\from the task.txt`); i++) await sleep(100);
    ok('the task synchronizes the job', existsSync(`${C}\\from the task.txt`), query());
    await sleep(1500); ok('and reports success', /:\s+0\s*$/m.test(query().split('\n').find((l) => l.startsWith('Last Result')) ?? ''), query());
  } finally {
    await click('dialog[open] button', 'Remove task'); await hasButton('Create task');
    ok('task removed', !query()); if (query()) run('schtasks', '/Delete', '/F', '/TN', task);
  }
  await key('Escape'); await sleep(300);
  await click('#menubar button', 'Tools'); await click('.menu-item', 'History'); await waitFor(`document.querySelector('dialog[open]')`); await sleep(250); await shot('51-history');
  ok('its run is in the history', (await text('dialog[open] .dialog-body')).includes('Automatic'), await text('dialog[open] .dialog-body'));
  ok('no error message', (await errors()) === '', await errors());
};
