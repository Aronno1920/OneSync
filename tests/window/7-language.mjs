// Changing the language in the options: everything follows at once, without a restart.
import { readFileSync } from 'node:fs';

export default async ({ root, ev, shot, key, click, sleep, waitFor, ok, text, errors, ready, state, createJob, openOptions, dialogClosed, control, set }) => {
  const saved = () => JSON.parse(readFileSync(`${root}\\data\\settings.json`, 'utf8')).settings.language;
  const catalog = (code) => JSON.parse(readFileSync(new URL(`../../locales/${code}.json`, import.meta.url), 'utf8'));
  const [en, de, es, bn] = ['en', 'de', 'es', 'bn'].map(catalog);
  const menus = () => ev(`[...document.querySelectorAll('#menubar button')].map((b) => b.textContent).join()`);
  const expected = (c) => ['file', 'edit', 'view', 'job', 'tools', 'help'].map((m) => c[`menu.${m}`]).join();
  const language = control('general.language');

  await ready(); await createJob('Documents', `${root}\\A`, `${root}\\B`);
  await click('#actions button', en['action.synchronize']); await state('Finished');
  ok('English at first', (await menus()) === expected(en) && await ev(`document.documentElement.lang`) === 'en');

  await openOptions('general');
  const offered = await ev(`[...${language}.options].map((o) => o.text)`);
  ok('every language is offered under its own name', JSON.stringify(offered) === JSON.stringify([en['general.language.system'], ...[bn, de, en, es].map((c) => c['language.name']).sort((a, b) => offered.indexOf(a) - offered.indexOf(b))]), offered.join());
  await key('Escape'); await dialogClosed();

  for (const c of [de, es, bn]) {
    const name = c['language.name'];
    await openOptions('general'); await set(language, name);
    await ev(`document.querySelector('dialog[open] footer .btn:nth-child(2)').click()`);   // Apply
    await waitFor(`document.querySelector('dialog[open] h2')?.textContent === ${JSON.stringify(c['options.title'])}`); await sleep(400);
    ok(`${name}: the options stay open and change`, (await text('.page-title')) === c['page.general'] && (await text('[data-setting="general.language"] .setting-title')) === c['general.language'], await text('.page-title'));
    ok(`${name}: the choice is shown and saved`, (await ev(`${language}.selectedOptions[0].text`)) === name && c === catalogOf(saved()), saved());
    await shot(`80-options-${saved()}`);
    await key('Escape'); await dialogClosed();
    ok(`${name}: menus`, (await menus()) === expected(c), await menus());
    ok(`${name}: buttons and state`, (await text('#actions')).includes(c['action.synchronize']) && (await text('.state-text')) === c['run.success'], await text('#actions'));
    ok(`${name}: table and tabs`, (await text('#table .thead')).includes(c['column.direction']) && (await text('#tabs')).includes(c['tab.unchanged']), await text('#table .thead'));
    // Lines that were written in another language before.
    const started = (x) => x['log.sync_started'].replace('{job}', 'Documents');
    ok(`${name}: earlier messages in the log`, (await text('.log-lines')).includes(started(c)) && !(await text('.log-lines')).includes(started(en)), await text('.log-lines'));
    await click('#menubar [data-menu="menu.tools"]'); await click('.menu-item', c['menu.history']); await waitFor(`document.querySelector('dialog[open] table')`); await sleep(200);
    ok(`${name}: earlier results in the history`, (await text('dialog[open]')).includes(c['run.success']) && (await text('dialog[open]')).includes(c['history.started']), await text('dialog[open]'));
    await key('Escape'); await dialogClosed();
    ok(`${name}: the page knows its language`, await ev(`document.documentElement.lang`) === saved());
  }
  function catalogOf(code) { return { en, de, es, bn }[code]; }

  // The next program start has to find it.
  await openOptions('general'); await set(language, de['language.name']);
  await click('dialog[open] footer .primary'); await dialogClosed();
  ok('saved for the next start', saved() === 'de' && (await menus()) === expected(de));
  ok('no error message', (await errors()) === '', await errors());
};
