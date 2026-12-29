// The window in every size, from the smallest to a large screen: it uses the space there is,
// nothing scrolls that does not have to, and the options fit in. OneSync starts maximized, so
// its first size is that of the screen.
import { mkdirSync, utimesSync, writeFileSync } from 'node:fs';

const SIZES = [[860, 560], [1180, 780], [1366, 705], [1920, 1017], [2560, 1377], [3840, 2097], [1280, 657]];

export default async ({ root, ev, shot, resize, key, click, sleep, ok, state, errors, ready, createJob, openOptions, showPage, dialogClosed }) => {
  for (const d of ['A', 'B']) {
    mkdirSync(`${root}\\${d}\\Many`);
    for (let n = 100; n < 400; n++) { const f = `${root}\\${d}\\Many\\${n}.txt`; writeFileSync(f, 'the same'); utimesSync(f, 1.7e9, 1.7e9); }
  }
  await ready(); await createJob('Documents', `${root}\\A`, `${root}\\B`);
  await click('#actions button', 'Analyze'); await state('Analysis finished'); await sleep(400);

  for (const [width, height] of SIZES) {
    const size = `${width} x ${height}`;
    await resize(width, height); await sleep(400);
    const m = await ev(`(() => {
      const box = (s) => document.querySelector(s).getBoundingClientRect(), main = document.querySelector('#main'), root = document.documentElement;
      const rows = [...document.querySelectorAll('.tr')], list = box('.scroll');
      return {
        rows: rows.length, filled: rows[rows.length - 1].getBoundingClientRect().bottom - list.bottom, list: list.height,
        pageScrolls: main.scrollHeight - main.clientHeight, sideways: Math.max(root.scrollWidth - innerWidth, main.scrollWidth - main.clientWidth),
        right: innerWidth - box('#table').right, bottom: innerHeight - box('#log').bottom, gap: box('#log').top - box('#table').bottom,
      };
    })()`);
    ok(`${size}: the list fills its frame, only visible rows are drawn`, m.filled >= -1 && m.rows < m.list / 26 + 22, JSON.stringify(m));
    ok(`${size}: the window is used up to its edges, without scrolling the page`, m.pageScrolls < 2 && m.sideways < 1 && m.right < 16 && m.bottom < 1 && m.gap < 12, JSON.stringify(m));
    if (height > 700) ok(`${size}: the list gets the space that is left`, m.list > height * 0.35, JSON.stringify(m));
    // With the longest words of all languages, put into the titles for a moment.
    const titles = await ev(`(() => {
      const [, , size, time, direction] = [...document.querySelectorAll('#table .thead button.th .ellipsis')], all = [size, time, direction];
      const before = all.map((e) => e.textContent), words = ['Dimensiune', 'Ժամանակ', 'Направление'];
      all.forEach((e, n) => { e.textContent = words[n]; });
      const [s, t, d] = all.map((e) => e.getBoundingClientRect());
      const result = { sizeToTime: t.left - s.right, timeToDirection: d.left - t.right, cut: all.some((e) => e.scrollWidth > e.clientWidth) };
      all.forEach((e, n) => { e.textContent = before[n]; });
      return result;
    })()`);
    ok(`${size}: long titles of the columns keep their distance`, titles.sizeToTime > 3 && titles.timeToDirection > 3 && !titles.cut, JSON.stringify(titles));
    await shot(`80-${width}`);

    await openOptions('general');
    const share = await ev(`document.querySelector('dialog[open]').offsetHeight / Math.min(1040, innerHeight - 24)`);
    ok(`${size}: the options leave a part of the window free`, height < 700 ? share >= 0.79 && share < 0.92 : Math.abs(share - 0.8) < 0.01, String(share));
    const wrong = [];
    for (const page of await ev(`[...document.querySelectorAll('.options-nav button')].map((b) => b.dataset.page)`)) {
      await showPage(page);
      const p = await ev(`(() => { const e = document.querySelector('.options-page'), d = document.querySelector('dialog[open]').getBoundingClientRect();
        return { sideways: e.scrollWidth - e.clientWidth, down: e.scrollHeight - e.clientHeight, outside: d.left < 0 || d.top < 0 || d.right > innerWidth || d.bottom > innerHeight }; })()`);
      if (p.sideways > 0 || p.outside) wrong.push(`${page} ${JSON.stringify(p)}`);
      // On a large screen, scrolling is left to the pages that are long by nature.
      if (height > 1000 && p.down > 0 && !['general', 'filters', 'handling', 'automatic', 'actions', 'job_actions', 'transfers', 'rules'].includes(page)) wrong.push(`${page} scrolls by ${p.down}`);
      if (width === 1920 && ['general', 'log', 'filters'].includes(page)) await shot(`81-${page}`);
    }
    ok(`${size}: every page of the options fits in`, !wrong.length, wrong.join('; '));
    await key('Escape'); await dialogClosed();
  }
  ok('no error message', (await errors()) === '', await errors());
};
