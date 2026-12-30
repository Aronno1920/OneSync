// Several jobs at once, jobs that take turns, checking files, and jobs that run in the background. No Windows service is
// set up: "onesync-cli --daemon" does the same work.
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, statSync, utimesSync, writeFileSync } from 'node:fs';

export default async ({ root, ev, shot, key, type, click, sleep, waitFor, ok, state, text, errors, ready, setFolder, createJob, openOptions, showPage, dialogClosed, control, CHECKBOX, set }) => {
  const jobs = () => ev(`[...document.querySelectorAll('.job')].map((e) => e.innerText.replace(/\\s+/g, ' ')).join('; ')`);
  const group = (name) => ev(`[...document.querySelectorAll('dialog[open] fieldset, dialog[open] section')].find((e) => e.innerText.trim().startsWith(${JSON.stringify(name)}))?.innerText.replace(/\\s+/g, ' ') ?? ''`);
  const logged = (what) => ev(`[...document.querySelectorAll('.log-line span')].filter((l) => l.textContent.includes(${JSON.stringify(what)})).length`);
  const inMenu = async (entry) => { await click('#menubar button', 'Job'); await sleep(200); await click('.menu-item', entry); };

  await ready();
  await createJob('First', `${root}\\A`, `${root}\\B`);

  console.log('-- options');
  await openOptions('general'); await sleep(500); await shot('70-service');
  const service = await group('Windows service');
  ok('the options say whether there is a Windows service', service.includes('The Windows service is not set up') && service.includes('Set up…') && service.includes('Automatic jobs run even when nobody is logged on'), service);
  await showPage('transfers'); await shot('71-transfers');
  ok('jobs do not take turns, and locked files are copied', await ev(`!${control('transfers.queue', CHECKBOX)}.checked && ${control('transfers.shadow', CHECKBOX)}.checked`));
  ok('the number of jobs at the same time is automatic', (await ev(`${control('transfers.together', 'select')}.selectedIndex`)) === 0);
  // Slow enough to see what happens.
  await set(control('transfers.limit', CHECKBOX), true);
  await set(control('transfers.limit.rate', 'input'), '1024');
  await click('dialog[open] button', 'OK'); await dialogClosed();

  console.log('-- several jobs at once');
  mkdirSync(`${root}\\C\\Other`); mkdirSync(`${root}\\C\\From`); writeFileSync(`${root}\\C\\From\\second.txt`, Buffer.alloc(3 << 20, 50));
  await key('n', 'ctrl'); await waitFor(`document.querySelector('dialog[open]')`); await type('Second'); await key('Enter'); await dialogClosed();
  await setFolder(0, `${root}\\C\\From`); await setFolder(1, `${root}\\C\\Other`);
  await click('.job', 'First'); await click('#actions button', 'Synchronize'); await state('Synchronizing');
  await click('.job', 'Second'); await click('#actions button', 'Synchronize'); await state('Synchronizing'); await sleep(700); await shot('72-together');
  ok('the list shows both at work', /First.*Synchronizing\u2026 \u00b7 \d+%.*Second.*Synchronizing\u2026 \u00b7 \d+%/.test(await jobs()), await jobs());
  ok('each has its own progress', await ev(`[...document.querySelectorAll('.job .bar')].filter((b) => b.hasAttribute('aria-valuenow')).length === 2`));
  await ev(`[...document.querySelectorAll('.job')].find((e) => e.innerText.includes('Second')).querySelector('.btn').click()`); await sleep(1000);
  ok('stopping one in the list leaves the other alone', /First.*Synchronizing/.test(await jobs()) && !/Second.*Synchronizing/.test(await jobs()) && !existsSync(`${root}\\C\\Other\\second.txt`), await jobs());
  await click('.job', 'First'); await state('Finished', 30000);
  ok('which finishes', existsSync(`${root}\\B\\Projects\\photo.jpg`));

  console.log('-- taking turns');
  await openOptions('transfers'); await set(control('transfers.queue', CHECKBOX), true); await click('dialog[open] button', 'OK'); await dialogClosed();
  writeFileSync(`${root}\\A\\Projects\\film.bin`, Buffer.alloc(4 << 20, 1));
  await click('#actions button', 'Synchronize'); await state('Synchronizing');
  await click('.job', 'Second'); await click('#actions button', 'Synchronize'); await state('Waiting for its turn'); await sleep(300); await shot('72-queue');
  ok('the second job waits and says for whom', (await text('#main')).includes('First') && !existsSync(`${root}\\C\\Other\\second.txt`), await text('#main'));
  ok('the list shows both', /First.*Synchronizing.*Second.*Waiting for its turn/.test(await jobs()), await jobs());
  await state('Finished', 30000);
  ok('it runs when the first one has finished', existsSync(`${root}\\C\\Other\\second.txt`) && existsSync(`${root}\\B\\Projects\\film.bin`));

  console.log('-- checking files');
  await click('.job', 'First');
  const damaged = `${root}\\B\\Projects\\plan.txt`, before = statSync(damaged);
  writeFileSync(damaged, 'pLan\r\n'); utimesSync(damaged, before.atimeMs / 1000, before.mtimeMs / 1000);
  await inMenu('Analyze'); await state('Analysis finished'); await sleep(300);
  ok('an analysis does not see the damage', !(await text('#tabs')).includes('Conflicts'), await text('#tabs'));
  await inMenu('Check files'); await state('Checking files'); await sleep(500); await shot('73-checking');
  await state('Analysis finished', 30000); await sleep(400); await shot('74-damaged');
  ok('a check finds it and asks', (await text('#main')).includes('plan.txt') && (await text('#tabs')).replace(/\s+/g, '').includes('Conflicts1'), await text('#tabs'));
  await click('#actions button', 'Clear'); await sleep(400);

  console.log('-- in the background');
  await click('.job', 'Second');
  await openOptions('automatic'); await set(control('automatic.on_change', CHECKBOX), true); await set(control('automatic.on_change', 'select'), 'immediately'); await shot('75-automatic');
  await click('dialog[open] button', 'OK'); await dialogClosed();
  const daemon = spawn(`${process.env.ONESYNC_BIN}\\onesync-cli.exe`, ['--daemon', '--data-dir', `${root}\\data`], { stdio: 'ignore', windowsHide: true });
  try {
    await sleep(3000);
    writeFileSync(`${root}\\C\\From\\large.bin`, Buffer.alloc(8 << 20, 7));
    await state('Synchronizing', 20000); await sleep(700); await shot('76-background');
    ok('the window shows what runs in the background', (await text('#main')).includes('This job runs in the background'), await text('#main'));
    const listed = (what) => waitFor(`document.querySelector('.job.active').innerText.includes(${JSON.stringify(what)})`, 5000);
    await click('#actions button', 'Pause'); await listed('Paused');
    ok('it can be paused', true);
    await click('#actions button', 'Resume'); await listed('Synchronizing');
    await click('#actions button', 'Stop'); await waitFor(`!document.querySelector('.state-text')?.textContent.startsWith('Synchronizing')`, 10000); await sleep(1500);
    ok('and stopped', !existsSync(`${root}\\C\\Other\\large.bin`), await jobs());
    writeFileSync(`${root}\\C\\From\\third.txt`, 'third');
    await state('Finished', 40000); await sleep(1500); await shot('77-background-done');
    ok('the next change is copied there', existsSync(`${root}\\C\\Other\\third.txt`) && existsSync(`${root}\\C\\Other\\large.bin`));
    ok('the log shows its messages', (await logged('third.txt')) === 1, await logged('third.txt'));
  } finally {
    daemon.kill();
  }
  await sleep(4000);
  writeFileSync(`${root}\\C\\From\\fourth.txt`, 'fourth');
  await state('Finished', 20000); await sleep(300); await shot('78-window-again');
  ok('the window takes over when that program is gone', existsSync(`${root}\\C\\Other\\fourth.txt`));
  ok('no error message', (await errors()) === '', await errors());
};
