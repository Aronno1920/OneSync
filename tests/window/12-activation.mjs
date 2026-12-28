// The ten days of the free edition, and activating OneSync Pro: wrong keys, a valid one, and what
// the window shows afterwards.
// The valid key comes from onesync-keys, which needs the private key of the developer.
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';

export default async ({ root, ev, shot, key, type, click, sleep, waitFor, ok, text, state, errors, ready, createJob, dialogClosed }) => {
  const stored = `${root}\\data\\activation.txt`;
  const make = (id) => { try { return execFileSync(`${root}\\..\\bin\\onesync-keys.exe`, [id], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim(); } catch { return ''; } };
  const fromHelp = async (name) => { await click('#menubar button', 'Help'); await click('.menu-item', name); await waitFor(`document.querySelector('dialog[open]')`); await sleep(250); };
  const body = () => text('dialog[open] .dialog-body');
  const field = `document.querySelector('.activation-key input')`;
  const disabled = () => ev(`document.querySelector('.activation-key .btn').disabled`);
  const enter = async (value) => { await ev(`${field}.select()`); await type(value); };

  await ready();
  console.log('-- not activated');
  ok('the menu bar shows how long the free edition works', (await text('#edition')) === 'Free edition: 10 days left', await text('#edition'));
  await fromHelp('About'); ok('"About" does not claim Pro', !(await body()).includes('Pro') && (await body()).includes('10 days left'), await body()); await key('Escape'); await dialogClosed();
  await fromHelp('Pro activation');
  ok('the window tells how long the free edition works', (await body()).includes('works for 10 days. 10 days are left'), await body());
  const id = await ev(`document.querySelector('.activation-id input').value`);
  ok('a Computer Hardware ID is shown', /^[0-9A-F]{16}$/.test(id), id);
  ok('the ID cannot be changed', await ev(`document.querySelector('.activation-id input').readOnly`));
  ok('the cursor is in the box for the key', await ev(`document.activeElement === ${field}`));
  ok('nothing to check yet', await disabled());
  ok('the window says how to get a license', (await body()).includes('not obtained a Pro license'), await body());
  await shot('120-activation');

  console.log('-- wrong keys');
  await enter('1234-5678'); await click('.activation-key .btn'); await waitFor(`!document.querySelector('.problem').hidden`);
  ok('an incomplete key is recognized', (await body()).includes('not a complete activation key'), await body());
  await enter('9'); ok('typing hides the message', await ev(`document.querySelector('.problem').hidden`));
  const other = make(id === '0123456789ABCDEF' ? 'FEDCBA9876543210' : '0123456789ABCDEF');
  if (other) {
    await enter(other); await key('Enter'); await waitFor(`!document.querySelector('.problem').hidden`);
    ok('the key of another computer is refused', (await body()).includes('does not activate this computer'), await body());
    await shot('121-wrong-key');
  }
  ok('nothing was stored', !existsSync(stored));
  await click('dialog[open] footer button', 'Cancel'); await dialogClosed();

  console.log('-- the days go by');
  const started = (days) => execFileSync(`${root}\\..\\bin\\onesync-keys.exe`, ['--free-edition', String(days), `${root}\\data`]);
  const copied = (name) => existsSync(`${root}\\C\\${name}`);
  await createJob('Documents', `${root}\\A`, `${root}\\C`);
  started(7); await key('F5'); await sleep(400);
  ok('three days before the end', (await text('#edition')) === 'Free edition: 3 days left', await text('#edition'));
  started(9); await key('F5'); await sleep(400);
  ok('the last day', (await text('#edition')) === 'Free edition: 1 day left', await text('#edition'));
  await click('#actions button', 'Synchronize'); await state('Finished'); ok('jobs still run', copied('Docs\\readme.txt'));
  started(10); await key('F5'); await sleep(400);
  ok('after ten days, the time is over', (await text('#edition')) === 'Free edition: time is over', await text('#edition'));
  writeFileSync(`${root}\\A\\late.txt`, 'late');
  for (const b of ['Analyze', 'Synchronize']) {
    await click('#actions button', b); await waitFor(`document.querySelector('dialog[open] .activation-key')`); await sleep(250);
    ok(`"${b}" asks for the key instead`, (await body()).includes('10 days of the free edition are over'), await body());
    if (b === 'Analyze') await shot('123-over');
    await key('Escape'); await dialogClosed();
  }
  const refused = await ev(`(async () => window.__TAURI__.core.invoke('start', { job: (await window.__TAURI__.core.invoke('get_profile')).jobs[0].id, sync: true }).then(() => '', String))()`);
  ok('the engine refuses as well', refused.includes('free edition are over') && !copied('late.txt'), refused);
  await ev('location.reload()'); await waitFor(`document.querySelector('dialog[open] .activation-key')`);
  ok('at the next start, the window opens by itself', true); await shot('124-over-at-start');
  await key('Escape'); await dialogClosed();

  if (!other) { console.log('skip a valid key: the private key of the developer is not on this computer'); return; }
  console.log('-- the right key');
  const right = make(id);
  await fromHelp('Pro activation'); await enter(` ${right.toLowerCase()} `); await click('.activation-key .btn'); await dialogClosed();
  ok('the window confirms it', (await text('#toasts')).includes('OneSync Pro is activated'), await text('#toasts'));
  ok('the key is stored', existsSync(stored) && readFileSync(stored, 'utf8') === right.toLowerCase());
  ok('the menu bar no longer counts days', await ev(`document.querySelector('#edition').hidden`));
  await click('#actions button', 'Synchronize'); await waitFor(`document.querySelector('#footer').hidden && document.querySelector('.state-text').matches('.finished')`); await sleep(500);
  ok('jobs run again', copied('late.txt'));
  await fromHelp('About'); ok('"About" shows Pro', /OneSync Pro \d/.test(await body()), await body()); await key('Escape'); await dialogClosed();
  await fromHelp('Pro activation');
  ok('the window shows the activation instead of asking again', (await body()).includes('is activated on this computer') && !(await ev(`!!${field}`)), await body());
  await shot('122-activated');
  await click('dialog[open] footer button', 'Close'); await dialogClosed();
  await ev('location.reload()'); await sleep(500); await ready();
  await fromHelp('About'); ok('it stays activated', /OneSync Pro \d/.test(await body()), await body()); await key('Escape'); await dialogClosed();
  ok('no error message', (await errors()) === '', await errors());
};
