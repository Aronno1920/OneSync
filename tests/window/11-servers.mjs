// The settings of folders on servers, and a job with a folder that OneSync offers on "another"
// computer: here, the console program does that on the same one.
import { spawn } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

export default async ({ root, ev, shot, key, click, sleep, waitFor, ok, text, state, errors, ready, createJob, dialogClosed, control, set }) => {
  const [A, B] = ['A', 'B'].map((d) => `${root}\\${d}`);
  const opened = () => waitFor(`document.querySelector('dialog[open]')`);
  const choose = (type) => ev(`(() => { const e = document.querySelectorAll('#folders .card')[1].querySelector('select'); e.value = ${JSON.stringify(type)}; e.dispatchEvent(new Event('change', { bubbles: true })); })()`);
  await ready(); await createJob('Documents', A, B);

  for (const [type, settings] of [
    ['sftp', 'host,port,remote_path,account,secret,key_file,host_key'], ['webdav', 'url,account,secret'],
    ['s3', 'endpoint,region,bucket,prefix,path_style,access_key,secret_key'], ['onesync', 'host,offer_port,code,offered']]) {
    await choose(type); await opened(); await sleep(200); await shot(`60-${type}`);
    const seen = await ev(`[...document.querySelectorAll('dialog[open] [data-setting]')].map((e) => [e.dataset.setting.replace('folder.', ''), e.querySelector('.setting-title')?.textContent, e.querySelector('small')?.textContent, !!e.closest('fieldset')])`);
    ok(`${type}: every setting is there, named, explained and in a group`, seen.map(([k]) => k).join() === settings && seen.every(([, name, about, group]) => name && about?.length > 12 && group), JSON.stringify(seen));
    ok(`${type}: fits into the window`, await ev(`(() => { const d = document.querySelector('dialog[open]').getBoundingClientRect(), b = document.querySelector('dialog[open] .dialog-body'); return d.top >= 0 && d.bottom <= innerHeight && b.scrollWidth <= b.clientWidth; })()`));
    await key('Escape'); await dialogClosed();
  }
  ok('leaving the window changes nothing', JSON.parse(readFileSync(`${root}\\data\\settings.json`, 'utf8')).jobs[0].roots[1].location.type === 'folder');

  console.log('-- a folder on another computer');
  const cli = join(dirname(dirname(root)), 'tests', 'bin', 'onesync-cli.exe');
  const server = spawn(cli, ['--serve', B, '--port', '48201', '--data-dir', `${root}\\offer`], { windowsHide: true });
  try {
    let said = '';
    for (const s of [server.stdout, server.stderr]) s.on('data', (d) => { said += d; });
    for (let i = 0; i < 100 && !/Ctrl\+C/.test(said); i++) await sleep(100);
    const code = said.match(/[\w-]{70}/)?.[0];
    ok('the console program shows an access code', !!code, said);
    await choose('onesync'); await opened();
    const test = async () => { await click('dialog[open] button', 'Test'); await waitFor(`!/^(Connecting|Testing)?\\W*$/.test(document.querySelector('dialog[open] [role=status]').textContent)`); await sleep(1500); return text('dialog[open] [role=status]'); };
    await set(control('folder.host'), '127.0.0.1'); await set(control('folder.offer_port'), '48201');
    await set(control('folder.code'), code.slice(0, 20));
    let answer = await test(); ok('half an access code is refused, with a reason', /access code/i.test(answer), answer);
    const wrong = code.slice(0, -4) + (code.endsWith('AAAA') ? 'BBBB' : 'AAAA');
    await set(control('folder.code'), wrong); answer = await test(); ok('a wrong access code is refused', !/Connected/.test(answer) && answer.length > 12, answer);
    await set(control('folder.code'), code); answer = await test(); ok('the right one connects', /Connected\. The folder contains/.test(answer), answer);
    await shot('61-connected'); await click('dialog[open] button', 'OK'); await dialogClosed();
    ok('the access code is not stored in readable form', !readFileSync(`${root}\\data\\settings.json`, 'utf8').includes(code));
    await click('button', 'Synchronize'); await sleep(500);
    await waitFor(`document.querySelector('.state-text')?.textContent.startsWith('Synchronized') || document.querySelector('.state-text')?.textContent.startsWith('Finished') || document.querySelector('.banner')`, 30000).catch(() => {});
    ok('files have arrived in both directions', existsSync(`${B}\\Projects\\photo.jpg`) && existsSync(`${A}\\Docs\\only-b.txt`), await text('.state-text'));
    await shot('62-synchronized');
  } finally { server.kill(); }
  ok('no error message', (await errors()) === '', await errors());
};