// Started again after 7-language, with the same settings. Then back to the language of Windows.
import { readFileSync } from 'node:fs';

export default async ({ root, ev, click, ok, text, ready, openOptions, dialogClosed, control }) => {
  const de = JSON.parse(readFileSync(new URL('../../locales/de.json', import.meta.url), 'utf8'));
  const saved = () => JSON.parse(readFileSync(`${root}\\data\\settings.json`, 'utf8')).settings.language;
  await ready();
  ok('the language is kept between starts', (await text('#menubar')).includes(de['menu.tools']) && await ev(`document.documentElement.lang`) === 'de', await text('#menubar'));
  await openOptions('general');
  ok('and shown in the options', (await ev(`${control('general.language')}.selectedOptions[0].text`)) === de['language.name']);
  await ev(`(() => { const e = ${control('general.language')}; e.selectedIndex = 0; e.dispatchEvent(new Event('change')); })()`);
  await click('dialog[open] footer .primary'); await dialogClosed();
  const own = await ev('navigator.language');
  ok(`same as Windows: ${own}`, saved() === 'system' && (own.split('-')[0] === await ev(`document.documentElement.lang.split('-')[0]`) || await ev(`document.documentElement.lang`) === 'en'));
};
