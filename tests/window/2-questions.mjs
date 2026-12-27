// Every way to answer when OneSync asks something. The first case is a defect that a user
// reported: the question stayed on the screen and further clicks were refused.
import { readFileSync, writeFileSync, utimesSync } from 'node:fs';

export default async ({ root, ev, shot, key, click, sleep, waitFor, ok, state, text, errors, ready, createJob }) => {
  const file = (r) => `${root}\\${r}\\Docs\\readme.txt`;
  const got = (r) => readFileSync(file(r), 'latin1');
  const open = () => ev(`document.querySelectorAll('.message.open').length`);
  const asked = (ms = 5000) => waitFor(`document.querySelector('.message.open')`, ms);
  const answered = () => waitFor(`!document.querySelector('.message.open')`, 3000);
  const noError = async () => ok('no error message', (await errors()) === '', await errors());
  // The same file changed on both sides, `apart` seconds from each other.
  let clock = Date.now() / 1000 - 90000;
  const conflict = (a, b, apart = 10) => {
    clock += 100;
    for (const [r, content, at] of [['A', a, clock], ['B', b, clock + apart]]) { writeFileSync(file(r), content); utimesSync(file(r), at, at); }
  };

  await ready();
  await createJob('Documents', `${root}\\A`, `${root}\\B`);
  await click('#actions button', 'Synchronize'); await state('Finished');

  console.log('-- analyze, then Continue');
  conflict('edit in A', 'later edit in B!');
  await click('#actions button', 'Analyze'); await state('Analysis finished'); await asked();
  await click('#actions button', 'Synchronize'); await sleep(300); await shot('10-question');
  ok('Synchronize points at the question', await ev(`document.querySelector('.message.open').classList.contains('flash')`) && (await text('#toasts')).includes('Answer the highlighted question'));
  await click('.message.open button', 'Continue'); await answered();
  ok('question is gone after one click', (await open()) === 0);
  await click('#actions button', 'Synchronize'); await state('Finished');
  ok('newest version on both sides', got('A') === 'later edit in B!' && got('B') === got('A'), `${got('A')} / ${got('B')}`);
  await noError();

  console.log('-- synchronize at once, choose another direction while it waits');
  conflict('A wins this time', 'newer in B');
  await click('#actions button', 'Synchronize'); await state('Needs your decision'); await asked(); await sleep(400); await shot('11-waiting');
  ok('the job list shows it', (await text('.job.active')).includes('Needs your decision'), await text('.job.active'));
  await click('.message.open button', 'Show items'); await sleep(400);
  await click('.tr .dir'); await sleep(100); await click('.menu-item', 'Copy left to right'); await sleep(400);
  await click('.message.open button', 'Continue'); await state('Finished');
  ok('the chosen direction was used', got('B') === 'A wins this time' && got('A') === got('B'), `${got('A')} / ${got('B')}`);
  await noError();

  console.log('-- several clicks on Continue');
  conflict('once more A', 'once more, B newer');
  await click('.tab', 'All'); await click('#actions button', 'Synchronize'); await asked();
  await ev(`(() => { const b = [...document.querySelectorAll('.message.open button')].find((b) => b.textContent === 'Continue'); b.click(); b.click(); b.click(); })()`);
  await state('Finished'); await noError();

  console.log('-- leave the item out');
  conflict('keep A', 'keep B as well');
  await click('#actions button', 'Analyze'); await asked();
  await click('.message.open button', 'Leave these items out'); await answered();
  await click('#actions button', 'Synchronize'); await state('Finished');
  ok('both versions untouched', got('A') === 'keep A' && got('B') === 'keep B as well');

  console.log('-- stop and discard while a question is open');
  await click('#actions button', 'Synchronize'); await asked();
  await click('#actions button', 'Stop'); await answered();
  ok('stopped', (await text('.state-text')) === 'Stopped', await text('.state-text'));
  await click('#actions button', 'Clear'); await sleep(400);
  ok('cleared', (await ev(`document.querySelectorAll('.tr').length`)) === 0);
  await click('#actions button', 'Analyze'); await asked();
  await click('.message.open button', 'Discard this analysis'); await sleep(500);
  ok('discarded', (await ev(`document.querySelectorAll('.tr').length`)) === 0 && (await open()) === 0);
  ok('files untouched', got('A') === 'keep A' && got('B') === 'keep B as well');
  await noError();

  console.log('-- equally recent edits');
  conflict('same time A', 'same time, B', 1);
  await click('#actions button', 'Synchronize'); await asked();
  ok('says that nothing is copied', (await text('.message.open')).includes('not clear which version'), await text('.message.open'));
  await click('.message.open button', 'Continue'); await state('Finished');
  ok('unresolved conflict is reported', (await text('.state-text')) === 'Finished; 1 conflict left unresolved', await text('.state-text'));
  ok('both versions still there', got('A') === 'same time A' && got('B') === 'same time, B');
};
