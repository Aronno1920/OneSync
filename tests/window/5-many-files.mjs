// The list with 100,000 entries. Every time is measured from the action until the new rows are
// on the screen; clicks include a fixed pause of 0.15 s.
export default async ({ ev, shot, key, type, click, sleep, waitFor, ok, state, ready }) => {
  const shown = `[...document.querySelectorAll('.tr')].map((r) => r.innerText.replace(/\\s+/g, ' ')).join('\\n')`;
  const timed = async (name, limit, action, done) => {
    const before = JSON.stringify(await ev(shown)), start = performance.now();
    await action(); await waitFor(done ?? `(() => { const r = [...document.querySelectorAll('.tr')]; return r.length > 5 && r.every((x) => x.innerText.trim().length > 5) && ${shown} !== ${before}; })()`, 20000);
    const ms = Math.round(performance.now() - start);
    ok(`${name}: ${ms} ms`, ms < limit, `limit ${limit} ms`);
  };
  await ready();
  await timed('analysis', 20000, () => click('#actions button', 'Analyze'), `document.querySelector('.state-text').textContent.startsWith('Analysis finished') && document.querySelectorAll('.tr').length > 5`);
  const all = await ev(`document.querySelector('[data-tab="all"]').innerText.replace(/[^\\d,]/g, '')`);
  const rows = await ev(`document.querySelectorAll('.tr').length`);
  ok(`${all} entries, but only the visible rows are in the page`, rows < 100, rows);
  const scroller = `(() => { let e = document.querySelector('.tr'); while (!(e.scrollHeight > e.clientHeight + 50 && getComputedStyle(e).overflowY !== 'visible')) e = e.parentElement; return e; })()`;
  for (const part of [0.5, 1, 0.25, 0]) await timed(`jump to ${part * 100} %`, 500, () => ev(`(() => { const e = ${scroller}; e.scrollTop = (e.scrollHeight - e.clientHeight) * ${part}; })()`));
  for (const column of ['Size', 'Name', 'Name', 'Time']) await timed(`sort by ${column}`, 1000, () => click('.th', column));
  await key('f', 'ctrl');
  await timed('find', 1000, () => type('0777'), `document.querySelectorAll('.tr').length > 5 && [...document.querySelectorAll('.tr')].every((r) => r.innerText.includes('0777'))`);
  await shot('60-many-files'); await key('Escape'); await sleep(400);
  await timed('select all', 1000, () => key('a', 'ctrl', 'shift'), `document.querySelector('.selection')?.innerText.startsWith(${JSON.stringify(all)})`);
};
