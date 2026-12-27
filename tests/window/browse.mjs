// lifecycle.ps1 answers the folder dialog of Windows.
import { readFileSync } from 'node:fs';

export default async ({ root, ev, click, sleep, waitFor, ok, ready, createJob }) => {
  await ready(); await createJob('Browse');
  await click('#folders .card button', 'Browse');
  await waitFor(`document.querySelector('#folders input').value.length > 0`, 30000); await sleep(400);
  const saved = JSON.parse(readFileSync(`${root}\\data\\settings.json`, 'utf8')).jobs[0].roots[0].location.path;
  ok('Browse: the chosen folder is used and saved', (await ev(`document.querySelector('#folders input').value`)) === `${root}\\A` && saved === `${root}\\A`, saved);
};
