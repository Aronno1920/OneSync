// Changing the language in the options: everything follows at once, without a restart.
import { readdirSync, readFileSync } from 'node:fs';

const LOCALES = new URL('../../locales/', import.meta.url);
const CODES = readdirSync(LOCALES).map((f) => f.replace('.json', ''));
const file = (code) => JSON.parse(readFileSync(new URL(`${code}.json`, LOCALES), 'utf8'));
/** All texts of a language. The file of a region contains only what differs from the general one. */
const catalog = (code) => ({ ...(code.includes('-') && CODES.includes(code.split('-')[0]) ? file(code.split('-')[0]) : {}), ...file(code), code });

export default async ({ root, ev, shot, key, click, sleep, waitFor, ok, text, errors, ready, state, createJob, openOptions, dialogClosed, control, set }) => {
  const saved = () => JSON.parse(readFileSync(`${root}\\data\\settings.json`, 'utf8')).settings.language;
  const all = CODES.map(catalog).sort((a, b) => (a['language.english'] < b['language.english'] ? -1 : 1));
  const of = (code) => all.find((c) => c.code === code);
  const en = of('en');
  const menus = () => ev(`[...document.querySelectorAll('#menubar [data-menu]')].map((b) => b.textContent).join()`);
  const expected = (c) => ['file', 'edit', 'view', 'job', 'tools', 'help'].map((m) => c[`menu.${m}`]).join();
  const page = () => ev(`document.documentElement.lang + ' ' + document.documentElement.dir`);
  const direction = (c) => (['ar', 'he'].includes(c.code) ? 'rtl' : 'ltr');
  const language = control('general.language');

  await ready(); await createJob('Documents', `${root}\\A`, `${root}\\B`);
  await click('#actions button', en['action.synchronize']); await state('Finished');
  ok('English at first', (await menus()) === expected(en) && await page() === 'en ltr', `${await menus()} ${await page()}`);

  await openOptions('general');
  const offered = await ev(`[...${language}.options].map((o) => o.text)`);
  ok(`all ${all.length} languages are offered under their own names`, JSON.stringify(offered) === JSON.stringify([en['general.language.system'], ...all.map((c) => c['language.name'])]), offered.join());
  await key('Escape'); await dialogClosed();

  for (const c of ['de', 'es', 'bn', 'ar'].map(of)) {
    const name = c['language.name'];
    await openOptions('general'); await set(language, name);
    await ev(`document.querySelector('dialog[open] footer .btn:nth-child(2)').click()`);   // Apply
    await waitFor(`document.querySelector('dialog[open] h2')?.textContent === ${JSON.stringify(c['options.title'])}`); await sleep(400);
    ok(`${name}: the options stay open and change`, (await text('.page-title')) === c['page.general'] && (await text('[data-setting="general.language"] .setting-title')) === c['general.language'], await text('.page-title'));
    ok(`${name}: the choice is shown and saved`, (await ev(`${language}.selectedOptions[0].text`)) === name && c.code === saved(), saved());
    await shot(`80-options-${c.code}`);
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
    ok(`${name}: the page knows its language and direction`, await page() === `${c.code} ${direction(c)}`, await page());
  }

  // Every language in turn, set in the same way as by the options.
  const wrong = [];
  for (const c of all) {
    await ev(`(async () => {
      const { invoke } = window.__TAURI__.core, { settings } = await invoke('get_profile');
      await invoke('save_settings', { settings: { ...settings, language: ${JSON.stringify(c.code)} } });
    })()`);
    await waitFor(`document.documentElement.lang === ${JSON.stringify(c.code)}`); await sleep(100);
    const seen = [await menus(), await page(), saved(), await text('.state-text')].join(' / ');
    if (seen !== [expected(c), `${c.code} ${direction(c)}`, c.code, c['run.success']].join(' / ')) wrong.push(seen);
  }
  ok('the window follows each of them', !wrong.length, wrong.join('\n     '));

  // The next program start has to find it.
  const de = of('de');
  await openOptions('general'); await set(language, de['language.name']);
  await click('dialog[open] footer .primary'); await dialogClosed();
  ok('saved for the next start', saved() === 'de' && (await menus()) === expected(de));
  ok('no error message', (await errors()) === '', await errors());
};
